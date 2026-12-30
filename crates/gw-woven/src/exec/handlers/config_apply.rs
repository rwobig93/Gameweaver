//! `config_apply`: writes a server's configuration files.
//!
//! Every file is a path inside the server's install directory plus either whole content or an
//! edit (rendered items, merge or overwrite, or delete). Paths are validated and every read,
//! write and removal goes through a [`Confined`] root, so a path that escapes the install
//! directory, or resolves through a link out of it, fails with a stable code before anything
//! is written. Files are written with [`atomic::write`]; a file whose content would not change
//! is not touched.
//!
//! The result lists the SHA-256 of every file and a hash over all of them. A `Full` scope
//! stores that hash as the server's `config_hash`; a single-resource scope leaves it alone
//! because it does not cover the whole configuration.
//!
//! Applying while the server runs is allowed. A changed file whose edit says
//! `restart_required` sets the flag in the result; Woven does not restart anything.

use std::io::Read;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use gw_common::atomic;
use gw_common::fs_meta::EntryKind;
use gw_common::hash::{HashAlgorithm, Hasher};
use gw_common::paths::{Confined, FsError, validate_relative};
use gw_gamedef::formats::{self, FormatError, MAX_DOCUMENT_BYTES, Mode};
use gw_gamedef::{ContentType, ItemId, RenderedItem};
use gw_protocol::command::{
    CommandKind, ConfigEdit, ConfigFile, ConfigFormat, ConfigMode, ConfigScope,
};
use gw_protocol::event::{ConfigFileResult, ResultData};

use super::start_profile::StartProfiles;
use super::{CommandContext, Handler, HandlerResult};
use crate::exec::CommandError;
use crate::state::unix_now;

/// Largest file read or written when the command names no cap, in bytes.
pub const DEFAULT_MAX_FILE_BYTES: u64 = 1024 * 1024;

/// Failure codes of this handler, besides the [`FsError::code`] values.
pub mod codes {
    /// The existing file is not UTF-8 text.
    pub const NOT_UTF8: &str = "config_not_utf8";
    /// The existing file or the result is larger than the cap.
    pub const FILE_TOO_LARGE: &str = "file_too_large";
    /// The items cannot be merged into the existing file (parse, locator, value or conflict).
    pub const CONFIG_INVALID: &str = "config_invalid";
    /// The target is not a regular file.
    pub const NOT_A_FILE: &str = "not_a_file";
    /// The command is not a `config_apply`.
    pub const WRONG_KIND: &str = "unsupported_command";
}

/// Gives a freshly written file back to the account the game process runs as.
///
/// An atomic write keeps the mode bits of the file it replaces but the new file is owned by
/// the account Woven runs as. Once game servers run as a dedicated low-privilege user, the
/// runtime supplies an implementation that `chown`s the file (and any directories created for
/// it) to that user; until then [`KeepOwner`] does nothing.
pub trait OwnershipHandBack: Send + Sync + 'static {
    /// Called after `rel` was written inside `root`, with `rel` already validated.
    fn hand_back(&self, root: &Confined, rel: &str) -> std::io::Result<()>;
}

/// The default [`OwnershipHandBack`]: leaves ownership as written.
#[derive(Clone, Copy, Debug, Default)]
pub struct KeepOwner;

impl OwnershipHandBack for KeepOwner {
    fn hand_back(&self, _root: &Confined, _rel: &str) -> std::io::Result<()> {
        Ok(())
    }
}

/// The `config_apply` handler.
#[derive(Clone)]
pub struct ConfigApply {
    hand_back: Arc<dyn OwnershipHandBack>,
    default_max_bytes: u64,
}

impl std::fmt::Debug for ConfigApply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigApply")
            .field("default_max_bytes", &self.default_max_bytes)
            .finish_non_exhaustive()
    }
}

impl Default for ConfigApply {
    fn default() -> Self {
        Self {
            hand_back: Arc::new(KeepOwner),
            default_max_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }
}

impl ConfigApply {
    /// A handler that hands written files back through `hand_back`.
    #[must_use]
    pub fn with_hand_back(mut self, hand_back: Arc<dyn OwnershipHandBack>) -> Self {
        self.hand_back = hand_back;
        self
    }

    /// Sets the cap used when a command names none.
    #[must_use]
    pub fn with_default_max_bytes(mut self, bytes: u64) -> Self {
        self.default_max_bytes = bytes;
        self
    }

    /// Applies `files` below `root` and reports what happened. Blocking; the handler runs it
    /// on a blocking thread, tests call it directly.
    pub fn apply_files(
        &self,
        root: &Confined,
        files: &[ConfigFile],
    ) -> Result<Vec<FileOutcome>, CommandError> {
        files
            .iter()
            .map(|file| self.apply_file(root, file))
            .collect()
    }

    /// The handler Woven uses: written files go to the account games run as.
    pub fn for_games() -> Self {
        Self::default().with_hand_back(Arc::new(
            crate::runtime::isolation::GameOwnerHandBack::detect(),
        ))
    }

    /// Apply all of `files` or none: when one fails, the ones before it get their earlier
    /// content back. Deletions come last, because a link or a file above the cap cannot be put
    /// back. Blocking.
    pub(super) fn apply_all(
        &self,
        root: &Confined,
        files: &[ConfigFile],
    ) -> Result<Vec<FileOutcome>, FailedApply> {
        let deletes = |f: &ConfigFile| {
            f.edit
                .as_ref()
                .is_some_and(|e| e.format == ConfigFormat::Deleted)
        };
        let (last, first): (Vec<_>, Vec<_>) = files.iter().partition(|f| deletes(f));
        let mut before: Vec<(String, Option<Vec<u8>>)> = Vec::new();
        let mut outcomes = Vec::with_capacity(files.len());
        let mut result = Ok(());
        let mut restored = true;
        for file in first.into_iter().chain(last) {
            let kept = validate_relative(&file.path).ok().and_then(|rel| {
                let old = read_existing(root, &rel, MAX_DOCUMENT_BYTES as u64).ok()?;
                Some((rel, old))
            });
            match self.apply_file(root, file) {
                Ok(outcome) => {
                    if outcome.changed {
                        restored &= kept.is_some();
                        before.extend(kept);
                    }
                    outcomes.push(outcome);
                }
                Err(error) => {
                    // The file itself may have been written before the step that failed.
                    before.extend(kept);
                    result = Err(error);
                    break;
                }
            }
        }
        let Err(error) = result else {
            return Ok(outcomes);
        };
        for (rel, old) in before.iter().rev() {
            if let Err(reason) = self.put_back(root, rel, old.as_deref()) {
                tracing::warn!(%reason, path = %rel, "cannot put a configuration file back");
                restored = false;
            }
        }
        Err(FailedApply { error, restored })
    }

    /// Whether applying `files` would change nothing. Blocking.
    pub(super) fn in_place(&self, root: &Confined, files: &[ConfigFile]) -> bool {
        files
            .iter()
            .all(|file| self.plan_file(root, file).is_ok_and(|p| !p.changed))
    }

    fn put_back(&self, root: &Confined, rel: &str, old: Option<&[u8]>) -> Result<(), String> {
        match old {
            Some(bytes) => {
                atomic::write(root, rel, bytes).map_err(|e| e.to_string())?;
                self.hand_back
                    .hand_back(root, rel)
                    .map_err(|e| e.to_string())
            }
            None => match root.kind(rel) {
                Ok(None) => Ok(()),
                Ok(Some(EntryKind::File)) => root.remove(rel).map_err(|e| e.to_string()),
                Ok(Some(_)) => Err("it is not a regular file".to_owned()),
                Err(e) => Err(e.to_string()),
            },
        }
    }

    /// What applying `file` comes to; nothing is changed yet.
    fn plan_file(&self, root: &Confined, file: &ConfigFile) -> Result<Planned, CommandError> {
        let rel = validate_relative(&file.path).map_err(|e| fs_error(&FsError::from(e)))?;
        let edit = file.edit.as_ref();
        let cap = edit
            .and_then(|e| e.max_bytes)
            .unwrap_or(self.default_max_bytes)
            .min(MAX_DOCUMENT_BYTES as u64);

        if edit.is_some_and(|e| e.format == ConfigFormat::Deleted) {
            let changed = match root.kind(&rel).map_err(|e| fs_error(&e))? {
                None => false,
                Some(EntryKind::Dir) => return Err(fs_error(&FsError::IsDirectory { path: rel })),
                Some(_) => true,
            };
            return Ok(Planned {
                rel,
                text: None,
                changed,
            });
        }

        let existing = read_existing(root, &rel, cap)?;
        let new_text = match edit {
            None => file.content.expose().clone(),
            Some(edit) => render_edit(&rel, edit, existing.as_deref())?,
        };
        if new_text.len() as u64 > cap {
            return Err(too_large(&rel, cap));
        }
        Ok(Planned {
            changed: existing.as_deref() != Some(new_text.as_bytes()),
            rel,
            text: Some(new_text),
        })
    }

    fn apply_file(&self, root: &Confined, file: &ConfigFile) -> Result<FileOutcome, CommandError> {
        let Planned { rel, text, changed } = self.plan_file(root, file)?;
        match &text {
            _ if !changed => {}
            None => root.remove(&rel).map_err(|e| fs_error(&e))?,
            Some(text) => {
                if let Some((parent, _)) = rel.rsplit_once('/') {
                    root.create_dir_all(parent).map_err(|e| fs_error(&e))?;
                }
                atomic::write(root, &rel, text.as_bytes()).map_err(|e| fs_error(&e))?;
                self.hand_back.hand_back(root, &rel).map_err(|e| {
                    CommandError::new(
                        "ownership_failed",
                        format!("could not hand `{rel}` to the game account: {}", e.kind()),
                    )
                })?;
            }
        }
        let edit = file.edit.as_ref();
        Ok(FileOutcome {
            sha256: text.map(|text| sha256_hex(text.as_bytes())),
            path: rel,
            resource: edit.and_then(|e| e.resource.clone()),
            changed,
            restart_required: edit.is_some_and(|e| e.restart_required),
        })
    }
}

fn render_edit(
    rel: &str,
    edit: &ConfigEdit,
    existing: Option<&[u8]>,
) -> Result<String, CommandError> {
    let content = match edit.format {
        ConfigFormat::Ini => ContentType::Ini,
        ConfigFormat::Json => ContentType::Json,
        ConfigFormat::Xml => ContentType::Xml,
        ConfigFormat::Raw => ContentType::Raw,
        ConfigFormat::Deleted => ContentType::Deleted,
    };
    let mode = match edit.mode {
        ConfigMode::Merge => Mode::Merge,
        ConfigMode::Overwrite => Mode::Overwrite,
    };
    let items: Vec<RenderedItem> = edit
        .items
        .iter()
        .map(|i| RenderedItem {
            id: ItemId {
                path: i.path.clone(),
                category: i.category.clone(),
                key: i.key.clone(),
            },
            value: i.value.expose().clone(),
            duplicate_key: i.duplicate_key,
            remove: i.remove,
        })
        .collect();
    let existing = match (mode, existing) {
        (Mode::Merge, Some(bytes)) => Some(std::str::from_utf8(bytes).map_err(|_| {
            CommandError::new(
                codes::NOT_UTF8,
                format!("`{rel}` is not UTF-8 text and cannot be merged"),
            )
        })?),
        _ => None,
    };
    formats::apply(content, existing, &items, mode).map_err(|e| format_error(rel, &e))
}

/// What applying one file comes to.
struct Planned {
    /// Validated path relative to the install directory.
    rel: String,
    /// The whole new content; `None` when the file goes away.
    text: Option<String>,
    /// The file on disk is not like that yet.
    changed: bool,
}

/// A failed [`ConfigApply::apply_all`].
#[derive(Debug)]
pub(super) struct FailedApply {
    /// Why.
    pub(super) error: CommandError,
    /// Every file is as it was before.
    pub(super) restored: bool,
}

/// What happened to one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileOutcome {
    /// Validated path relative to the install directory.
    pub path: String,
    /// Resource name, when the command named one.
    pub resource: Option<String>,
    /// SHA-256 of the file now, `None` when it was deleted or never existed.
    pub sha256: Option<String>,
    /// Whether the file on disk changed.
    pub changed: bool,
    /// The file's edit asked for a restart when it changes.
    pub restart_required: bool,
}

impl FileOutcome {
    fn into_result(self) -> ConfigFileResult {
        ConfigFileResult {
            path: self.path,
            resource: self.resource,
            sha256: self.sha256,
            changed: self.changed,
        }
    }
}

/// SHA-256 over the per-file digests, sorted by path, as lowercase hex.
pub fn aggregate_hash(outcomes: &[FileOutcome]) -> String {
    let mut entries: Vec<(&str, &str)> = outcomes
        .iter()
        .map(|o| (o.path.as_str(), o.sha256.as_deref().unwrap_or("-")))
        .collect();
    entries.sort_unstable();
    let mut hasher = Hasher::new(HashAlgorithm::Sha256);
    for (path, digest) in entries {
        hasher.update(path.as_bytes());
        hasher.update(&[0]);
        hasher.update(digest.as_bytes());
        hasher.update(b"\n");
    }
    hasher.finalize().to_hex()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Hasher::new(HashAlgorithm::Sha256);
    hasher.update(bytes);
    hasher.finalize().to_hex()
}

/// The existing file, at most `cap` bytes. A link, directory or special file is refused.
fn read_existing(root: &Confined, rel: &str, cap: u64) -> Result<Option<Vec<u8>>, CommandError> {
    match root.kind(rel).map_err(|e| fs_error(&e))? {
        None => return Ok(None),
        Some(EntryKind::File) => {}
        Some(EntryKind::Link) => {
            return Err(fs_error(&FsError::Link {
                path: rel.to_owned(),
            }));
        }
        Some(EntryKind::Dir) => {
            return Err(fs_error(&FsError::IsDirectory {
                path: rel.to_owned(),
            }));
        }
        Some(_) => {
            return Err(CommandError::new(
                codes::NOT_A_FILE,
                format!("`{rel}` is not a regular file"),
            ));
        }
    }
    let file = root.open_read(rel).map_err(|e| fs_error(&e))?;
    let mut bytes = Vec::new();
    file.take(cap + 1).read_to_end(&mut bytes).map_err(|e| {
        fs_error(&FsError::Io {
            path: rel.to_owned(),
            source: e,
        })
    })?;
    if bytes.len() as u64 > cap {
        return Err(too_large(rel, cap));
    }
    Ok(Some(bytes))
}

fn too_large(rel: &str, cap: u64) -> CommandError {
    CommandError::new(
        codes::FILE_TOO_LARGE,
        format!("`{rel}` is larger than the {cap} byte limit"),
    )
}

fn fs_error(error: &FsError) -> CommandError {
    CommandError::new(error.code(), error.to_string())
}

fn format_error(rel: &str, error: &FormatError) -> CommandError {
    match error {
        FormatError::TooLarge { .. } => CommandError::new(codes::FILE_TOO_LARGE, error.to_string()),
        _ => CommandError::new(codes::CONFIG_INVALID, format!("`{rel}`: {error}")),
    }
}

impl Handler for ConfigApply {
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        let this = self.clone();
        Box::pin(async move {
            let CommandKind::ConfigApply {
                server_id,
                scope,
                files,
                ..
            } = kind
            else {
                return Err(CommandError::new(codes::WRONG_KIND, "not a config_apply"));
            };
            let id = server_id.to_string();
            StartProfiles::new(ctx.state()).finish(&id).await?;
            let record = ctx
                .state()
                .servers
                .get(&id)
                .await
                .map_err(|e| CommandError::state(&e))?
                .ok_or_else(|| {
                    CommandError::new(crate::exec::codes::UNKNOWN_SERVER, "unknown server")
                })?;
            let root = Confined::open_root(&record.install_dir).map_err(|e| fs_error(&e))?;
            let root = Arc::new(root);

            let mut outcomes = Vec::with_capacity(files.len());
            for file in files {
                if ctx.is_canceled() {
                    return Err(CommandError::canceled());
                }
                ctx.touch();
                let worker = this.clone();
                let root = Arc::clone(&root);
                let outcome = tokio::task::spawn_blocking(move || worker.apply_file(&root, &file))
                    .await
                    .map_err(|_| CommandError::new("woven_task_crashed", "config task failed"))??;
                outcomes.push(outcome);
            }

            let config_hash = aggregate_hash(&outcomes);
            if matches!(scope, ConfigScope::Full) {
                ctx.state()
                    .servers
                    .set_config_hash(&id, &config_hash, unix_now())
                    .await
                    .map_err(|e| CommandError::state(&e))?;
            }
            let restart_required = outcomes.iter().any(|o| o.changed && o.restart_required);
            Ok(Some(ResultData::ConfigApplied {
                config_hash,
                restart_required,
                files: outcomes.into_iter().map(FileOutcome::into_result).collect(),
            }))
        })
    }
}

#[cfg(test)]
mod tests;
