//! A game server's log files: which ones exist, their last lines and their content.
//!
//! The list comes from the server's effective game definition: `LogFile` resources, the
//! files directly inside `LogPathRoot` resources, and the console log files of the shim of
//! each launch step (`.gameweaver/` for the primary, `.gameweaver/s<n>/` for the others, n
//! from the step's place in start order). A client
//! names a log by `key`; the path is always resolved here from the definition, never taken
//! from the request, and Woven checks it against its own copy of the definition again before
//! it opens the file with the untrusted-file rules. Reads go through `log_fetch` commands, so
//! only a server on an online host can be read.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::http::StatusCode;
use futures_util::stream::{self, BoxStream, StreamExt};
use gw_db::repo::game_servers::GameServerRow;
use gw_gamedef::{Os, Resolved, ResourceType};
use gw_protocol::b64;
use gw_protocol::command::{CommandKind, LogSource};
use gw_protocol::event::{ConsoleLine, ResultData};
use gw_protocol::limits::{MAX_CONSOLE_BATCH, MAX_LOG_CHUNK_BYTES};
use tokio::sync::broadcast;
use uuid::Uuid;

use super::config::host_os;
use super::service::ServerService;
use crate::error::ApiError;
use crate::woven::commands::{CommandActor, CommandService, NewCommand};

/// Key of the shim's active console log. Another launch step's console logs are keyed
/// `<step key>:console[.<n>]`.
pub const CONSOLE_KEY: &str = "console";
/// Directory of the shim's console log files, relative to the server directory.
const CONSOLE_DIR: &str = ".gameweaver";
/// The step before the first start has the last index a host knows, which no other step gets: it
/// counts among the steps of its system.
const FIRST_START_INDEX: u8 = 3;
/// Name of the active console log file.
const CONSOLE_FILE: &str = "console.log";
/// How long one `log_fetch` may take before the request gives up.
const CALL_WAIT: Duration = Duration::from_secs(30);
/// Most bytes one download carries.
pub const MAX_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;
/// Longest log key accepted from a client.
const MAX_KEY_BYTES: usize = 256;
/// Most lines a tail returns.
pub const MAX_TAIL_LINES: u32 = 256;

/// What kind of log an entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogKind {
    /// The shim's captured console output.
    Console,
    /// A log file of the game.
    File,
}

impl LogKind {
    /// The wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Console => "console",
            Self::File => "file",
        }
    }
}

/// One log a client can read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    /// Key to read it by.
    pub key: String,
    /// File name.
    pub name: String,
    /// Kind of log.
    pub kind: LogKind,
    /// Size in bytes, when the host reported it.
    pub size_bytes: Option<u64>,
    /// Modification time in milliseconds since the Unix epoch, when the host reported it.
    pub modified_at: Option<i64>,
    /// The launch step whose console this is, for a step other than the primary.
    pub step: Option<String>,
}

/// The logs of a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogListing {
    /// The host is connected, so sizes and files of log directories are known.
    pub host_online: bool,
    /// Logs, console first.
    pub entries: Vec<LogEntry>,
}

/// The log resources of a definition for one OS.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogCatalog {
    files: Vec<(String, String)>,
    roots: Vec<(String, String)>,
    /// Launch steps other than the primary: key and console directory.
    steps: Vec<(String, String)>,
}

impl LogCatalog {
    /// The `LogFile` and `LogPathRoot` resources of `resolved` that exist on `os`.
    pub fn of(resolved: &Resolved, os: Os) -> Self {
        let mut catalog = Self::default();
        for resource in &resolved.resources {
            let path = match os {
                Os::Windows => resource.path_windows.as_deref(),
                Os::Linux => resource.path_linux.as_deref(),
            };
            let Some(path) = path.and_then(|p| gw_common::paths::validate_relative(p).ok()) else {
                continue;
            };
            match resource.kind {
                ResourceType::LogFile => catalog.files.push((resource.key.clone(), path)),
                ResourceType::LogPathRoot => catalog.roots.push((resource.key.clone(), path)),
                _ => {}
            }
        }
        let definition = resolved.to_definition();
        catalog.steps = gw_gamedef::secondary_steps(&definition, os)
            .into_iter()
            .chain(gw_gamedef::first_start_step(&definition, os).map(|s| (s, FIRST_START_INDEX)))
            .map(|(step, index)| (step.key.clone(), format!("{CONSOLE_DIR}/s{index}")))
            .collect();
        catalog
    }

    /// The path a log key names, resolved from the definition; `None` for any key that is
    /// not one of the server's logs.
    pub fn path_of(&self, key: &str) -> Option<String> {
        if key.is_empty() || key.len() > MAX_KEY_BYTES || key.chars().any(char::is_control) {
            return None;
        }
        if let Some(path) = console_path(CONSOLE_DIR, key) {
            return Some(path);
        }
        if let Some((step, rest)) = key.split_once(':')
            && let Some((_, dir)) = self.steps.iter().find(|(k, _)| k == step)
        {
            return console_path(dir, rest);
        }
        if let Some((_, path)) = self.files.iter().find(|(k, _)| k == key) {
            return Some(path.clone());
        }
        let (root_key, name) = key.rsplit_once('/')?;
        let (_, root) = self.roots.iter().find(|(k, _)| k == root_key)?;
        let name = gw_common::paths::validate_relative(name).ok()?;
        (!name.contains('/')).then(|| format!("{root}/{name}"))
    }
}

/// The path in `dir` of console log key `console` or `console.<n>`.
fn console_path(dir: &str, key: &str) -> Option<String> {
    let rolled = key.strip_prefix(CONSOLE_KEY)?;
    if rolled.is_empty() {
        return Some(format!("{dir}/{CONSOLE_FILE}"));
    }
    let n = rolled.strip_prefix('.')?;
    (!n.is_empty() && n.len() <= 3 && n.bytes().all(|b| b.is_ascii_digit()))
        .then(|| format!("{dir}/{CONSOLE_FILE}.{n}"))
}

fn coded(status: StatusCode, code: &'static str, message: impl Into<String>) -> ApiError {
    ApiError::Coded {
        status,
        code,
        message: message.into(),
    }
}

/// Reads the logs of servers through their hosts.
pub struct Logs<'a> {
    service: &'a ServerService,
    actor: CommandActor,
}

impl<'a> Logs<'a> {
    /// A reader acting for `actor`.
    pub const fn new(service: &'a ServerService, actor: CommandActor) -> Self {
        Self { service, actor }
    }

    async fn catalog(&self, row: &GameServerRow) -> Result<LogCatalog, ApiError> {
        let host = self.service.host(&row.host_id).await?;
        let os = host_os(&host.os).ok_or_else(|| {
            coded(
                StatusCode::CONFLICT,
                "host_os_unknown",
                "the host has not reported its operating system yet; wait until it connects",
            )
        })?;
        let effective = self.service.effective_config(row).await?;
        Ok(LogCatalog::of(&effective.resolved, os))
    }

    fn online(&self, row: &GameServerRow) -> Result<(), ApiError> {
        if self.service.woven.hub().is_online(&row.host_id) {
            Ok(())
        } else {
            Err(coded(
                StatusCode::CONFLICT,
                "host_offline",
                "the server's host is not connected",
            ))
        }
    }

    /// The logs of `row`. Sizes and the files of log directories need the host online; an
    /// offline host gives the definition's logs without them.
    pub async fn list(&self, row: &GameServerRow) -> Result<LogListing, ApiError> {
        let catalog = self.catalog(row).await?;
        let host_online = self.service.woven.hub().is_online(&row.host_id);
        let mut entries = self
            .console_entries(row, CONSOLE_DIR, None, host_online)
            .await;
        for (step, dir) in &catalog.steps {
            entries.extend(
                self.console_entries(row, dir, Some(step), host_online)
                    .await,
            );
        }
        for (key, path) in &catalog.files {
            entries.push(LogEntry {
                key: key.clone(),
                name: path.rsplit('/').next().unwrap_or(path).to_owned(),
                kind: LogKind::File,
                size_bytes: None,
                modified_at: None,
                step: None,
            });
        }
        if host_online {
            for (root_key, root) in &catalog.roots {
                let Ok(listed) = self.directory(row, root).await else {
                    continue;
                };
                for (name, size, modified) in listed {
                    entries.push(LogEntry {
                        key: format!("{root_key}/{name}"),
                        name,
                        kind: LogKind::File,
                        size_bytes: Some(size),
                        modified_at: Some(modified),
                        step: None,
                    });
                }
            }
        }
        Ok(LogListing {
            host_online,
            entries,
        })
    }

    /// The console log files in `dir` of launch step `step` (`None` for the primary), sorted
    /// by name. Without the host, or when it lists none, the active file alone without size.
    async fn console_entries(
        &self,
        row: &GameServerRow,
        dir: &str,
        step: Option<&str>,
        host_online: bool,
    ) -> Vec<LogEntry> {
        let key_of = |name: &str| {
            let key = name.replacen(CONSOLE_FILE, CONSOLE_KEY, 1);
            match step {
                Some(step) => format!("{step}:{key}"),
                None => key,
            }
        };
        let mut entries = Vec::new();
        if host_online && let Ok(listed) = self.directory(row, dir).await {
            for (name, size, modified) in listed {
                entries.push(LogEntry {
                    key: key_of(&name),
                    name,
                    kind: LogKind::Console,
                    size_bytes: Some(size),
                    modified_at: Some(modified),
                    step: step.map(str::to_owned),
                });
            }
            entries.sort_by(|a, b| a.name.cmp(&b.name));
        }
        if entries.is_empty() {
            entries.push(LogEntry {
                key: key_of(CONSOLE_FILE),
                name: CONSOLE_FILE.to_owned(),
                kind: LogKind::Console,
                size_bytes: None,
                modified_at: None,
                step: step.map(str::to_owned),
            });
        }
        entries
    }

    async fn directory(
        &self,
        row: &GameServerRow,
        path: &str,
    ) -> Result<Vec<(String, u64, i64)>, ApiError> {
        let data = self
            .call(
                row,
                LogSource::Directory {
                    path: path.to_owned(),
                },
                0,
            )
            .await?;
        let ResultData::FileList { entries } = data else {
            return Err(unexpected());
        };
        Ok(entries
            .into_iter()
            .filter(|e| !e.is_dir)
            .map(|e| (e.name, e.size_bytes, e.modified_at))
            .collect())
    }

    /// The last `lines` lines (1 to [`MAX_TAIL_LINES`]) of the log `key`.
    pub async fn tail(
        &self,
        row: &GameServerRow,
        key: &str,
        lines: u32,
    ) -> Result<Vec<ConsoleLine>, ApiError> {
        if lines == 0 || lines > MAX_TAIL_LINES {
            return Err(ApiError::Validation(format!(
                "tail: must be between 1 and {MAX_TAIL_LINES}"
            )));
        }
        let path = self.resolve(row, key).await?;
        self.online(row)?;
        let data = self.call(row, LogSource::File { path }, lines).await?;
        let ResultData::Logs { lines: got } = data else {
            return Err(unexpected());
        };
        let keep = usize::try_from(lines).unwrap_or(MAX_CONSOLE_BATCH);
        let skip = got.len().saturating_sub(keep);
        Ok(got.into_iter().skip(skip).collect())
    }

    async fn resolve(&self, row: &GameServerRow, key: &str) -> Result<String, ApiError> {
        self.catalog(row)
            .await?
            .path_of(key)
            .ok_or_else(|| ApiError::not_found("no such log"))
    }

    /// The content of the log `key`: the first chunk is read before this returns, so a
    /// missing or refused file is an error and not an empty download.
    pub async fn download(&self, row: &GameServerRow, key: &str) -> Result<Download, ApiError> {
        let path = self.resolve(row, key).await?;
        self.online(row)?;
        let name = file_name(&path);
        let first = self.chunk(row, &path, 0).await?;
        let service = self.service_handle();
        let (host_id, server_id) = (row.host_id.clone(), server_uuid(row)?);
        let actor = self.actor.clone();
        let state = Pull {
            commands: service,
            host_id,
            server_id,
            actor,
            path,
            offset: u64::try_from(first.0.len()).unwrap_or(u64::MAX),
            eof: first.1,
            first: Some(first.0),
        };
        let body = stream::unfold(state, Pull::next).boxed();
        Ok(Download { name, body })
    }

    fn service_handle(&self) -> Arc<CommandService> {
        Arc::clone(self.service.commands())
    }

    async fn chunk(
        &self,
        row: &GameServerRow,
        path: &str,
        offset: u64,
    ) -> Result<(Bytes, bool), ApiError> {
        chunk_of(
            self.service.commands(),
            &row.host_id,
            server_uuid(row)?,
            &self.actor,
            path,
            offset,
        )
        .await
    }

    async fn call(
        &self,
        row: &GameServerRow,
        source: LogSource,
        lines: u32,
    ) -> Result<ResultData, ApiError> {
        self.online(row)?;
        call(
            self.service.commands(),
            &row.host_id,
            server_uuid(row)?,
            &self.actor,
            source,
            lines,
        )
        .await
    }
}

fn server_uuid(row: &GameServerRow) -> Result<Uuid, ApiError> {
    Uuid::parse_str(&row.id).map_err(ApiError::internal)
}

fn unexpected() -> ApiError {
    coded(
        StatusCode::BAD_GATEWAY,
        "log_unexpected_result",
        "the host answered with something other than the log",
    )
}

/// The file name of `path`, reduced to characters that are safe in a header.
fn file_name(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '.') {
        "log.txt".to_owned()
    } else {
        cleaned
    }
}

/// A download in progress.
pub struct Download {
    /// The name to save the file under.
    pub name: String,
    /// The content, read from the host a chunk at a time.
    pub body: BoxStream<'static, Result<Bytes, std::io::Error>>,
}

struct Pull {
    commands: Arc<CommandService>,
    host_id: String,
    server_id: Uuid,
    actor: CommandActor,
    path: String,
    offset: u64,
    eof: bool,
    first: Option<Bytes>,
}

impl Pull {
    async fn next(mut self) -> Option<(Result<Bytes, std::io::Error>, Self)> {
        if let Some(first) = self.first.take() {
            return Some((Ok(first), self));
        }
        if self.eof {
            return None;
        }
        if self.offset >= MAX_DOWNLOAD_BYTES {
            let error = std::io::Error::other("the log is larger than the download limit");
            self.eof = true;
            return Some((Err(error), self));
        }
        match chunk_of(
            &self.commands,
            &self.host_id,
            self.server_id,
            &self.actor,
            &self.path,
            self.offset,
        )
        .await
        {
            Ok((bytes, eof)) => {
                self.offset += u64::try_from(bytes.len()).unwrap_or(0);
                self.eof = eof || bytes.is_empty();
                Some((Ok(bytes), self))
            }
            Err(error) => {
                tracing::warn!(%error, server = %self.server_id, "a log download stopped");
                self.eof = true;
                Some((
                    Err(std::io::Error::other("the host stopped answering")),
                    self,
                ))
            }
        }
    }
}

async fn chunk_of(
    commands: &Arc<CommandService>,
    host_id: &str,
    server_id: Uuid,
    actor: &CommandActor,
    path: &str,
    offset: u64,
) -> Result<(Bytes, bool), ApiError> {
    let data = call(
        commands,
        host_id,
        server_id,
        actor,
        LogSource::Chunk {
            path: path.to_owned(),
            offset,
            max_bytes: MAX_LOG_CHUNK_BYTES,
        },
        0,
    )
    .await?;
    let ResultData::FileContent { data_base64, eof } = data else {
        return Err(unexpected());
    };
    let bytes = b64::decode(&data_base64).ok_or_else(unexpected)?;
    Ok((Bytes::from(bytes), eof))
}

/// Queues one `log_fetch` and waits for its result.
async fn call(
    commands: &Arc<CommandService>,
    host_id: &str,
    server_id: Uuid,
    actor: &CommandActor,
    source: LogSource,
    tail_lines: u32,
) -> Result<ResultData, ApiError> {
    let mut finished = commands.subscribe_finished();
    let queued = commands
        .enqueue(NewCommand::new(
            host_id.to_owned(),
            CommandKind::LogFetch {
                server_id,
                source,
                tail_lines,
            },
            actor.clone(),
        ))
        .await?;
    let waited = tokio::time::timeout(CALL_WAIT, async {
        loop {
            match finished.recv().await {
                Ok(done) if done.command_id == queued.id => return Some(done),
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    })
    .await;
    let Ok(Some(done)) = waited else {
        return Err(coded(
            StatusCode::GATEWAY_TIMEOUT,
            "log_timeout",
            "the host did not answer in time",
        ));
    };
    if let Some(data) = done.data.clone() {
        return Ok(data);
    }
    let stored = commands.get(&queued.id).await.map_err(ApiError::internal)?;
    let code = stored
        .and_then(|r| r.error_code)
        .unwrap_or_else(|| done.state.to_owned());
    Err(failure(&code))
}

/// The API error for a failure code of Woven's log handler.
fn failure(code: &str) -> ApiError {
    match code {
        "log_not_found" => ApiError::not_found("the log file does not exist"),
        "log_not_allowed" => coded(
            StatusCode::CONFLICT,
            "log_not_allowed",
            "the host does not list this file as a log of the game",
        ),
        "log_untrusted" => coded(
            StatusCode::CONFLICT,
            "log_untrusted",
            "the host refused the file because the game account does not own it plainly",
        ),
        "unknown_server" => coded(
            StatusCode::CONFLICT,
            "unknown_server",
            "the host does not manage this server",
        ),
        "unsupported_command" => coded(
            StatusCode::BAD_GATEWAY,
            "log_unsupported",
            "the host cannot read logs",
        ),
        _ => coded(
            StatusCode::BAD_GATEWAY,
            "log_failed",
            "the host could not read the log",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> LogCatalog {
        LogCatalog {
            files: vec![("main".into(), "Saved/server.log".into())],
            roots: vec![("logs".into(), "logs".into())],
            steps: vec![("db".into(), ".gameweaver/s1".into())],
        }
    }

    #[test]
    fn the_step_before_the_first_start_has_a_log_of_its_own() {
        let definition = serde_json::json!({
            "schema_version": 1,
            "launch": [
                { "key": "create", "executable": "bin/game", "first_start": { "creates": "a.zip" } },
                { "key": "db", "executable": "bin/db" },
                { "key": "game", "executable": "bin/game" },
            ],
        });
        let definition = gw_gamedef::Definition::from_json(&definition.to_string()).unwrap();
        let none = gw_gamedef::ProfileOverlay::default();
        let catalog = LogCatalog::of(&gw_gamedef::resolve(&definition, None, &none), Os::Linux);
        let path = |key: &str| catalog.path_of(key).unwrap();
        assert_eq!(path("create:console"), ".gameweaver/s3/console.log");
        assert_eq!(path("db:console"), ".gameweaver/s1/console.log");
        assert_eq!(
            usize::from(FIRST_START_INDEX) + 1,
            gw_gamedef::validate::MAX_STEPS_PER_OS
        );
    }

    #[test]
    fn keys_resolve_only_to_paths_of_the_definition() {
        let catalog = catalog();
        assert_eq!(catalog.path_of("main").as_deref(), Some("Saved/server.log"));
        assert_eq!(catalog.path_of("logs/a.log").as_deref(), Some("logs/a.log"));
        assert_eq!(
            catalog.path_of("console").as_deref(),
            Some(".gameweaver/console.log")
        );
        assert_eq!(
            catalog.path_of("console.2").as_deref(),
            Some(".gameweaver/console.log.2")
        );
        assert_eq!(
            catalog.path_of("db:console").as_deref(),
            Some(".gameweaver/s1/console.log")
        );
        assert_eq!(
            catalog.path_of("db:console.3").as_deref(),
            Some(".gameweaver/s1/console.log.3")
        );
        for bad in [
            "",
            "other",
            "logs/../secret.cfg",
            "logs/sub/a.log",
            "logs/",
            "logs/..",
            "../logs/a.log",
            "console.x",
            "console.1234",
            "consolex",
            "/etc/passwd",
            "logs\\a.log/b",
            "main\n",
            "db:",
            "db:console.x",
            "db:../console",
            "proxy:console",
            "main:console",
            ":console",
            "db:console:console",
        ] {
            assert_eq!(catalog.path_of(bad), None, "{bad:?}");
        }
        assert_eq!(catalog.path_of(&"k".repeat(MAX_KEY_BYTES + 1)), None);
    }

    #[test]
    fn download_names_are_safe_header_values() {
        assert_eq!(file_name("logs/server 1.log"), "server_1.log");
        assert_eq!(file_name("logs/..\""), ".._");
        assert_eq!(file_name("a/.."), "log.txt");
        assert_eq!(file_name(".gameweaver/console.log.1"), "console.log.1");
    }
}
