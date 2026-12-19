//! `log_fetch`: list, tail and read the log files of a game server.
//!
//! The game account writes these files, so Woven treats them as untrusted. A path is served
//! only when the server's stored game definition names it: a `LogFile` resource, a file
//! directly inside a `LogPathRoot` resource, or a console log file of a shim:
//! `.gameweaver/console.log[.N]` for the primary launch step and
//! `.gameweaver/s<n>/console.log[.N]` (n = 1 to 3) for the other launch steps. Every file is
//! opened through [`Confined::open_read_untrusted`] (links, hard links, devices and files owned
//! by anyone but the game account are refused) and read through that handle. Text is cleaned
//! of control characters before it leaves the host.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use gw_common::fs_meta::{EntryKind, FileOwner};
use gw_common::paths::{Confined, FsError, validate_relative};
use gw_gamedef::{Definition, Os, ResourceType};
use gw_protocol::b64;
use gw_protocol::command::{CommandKind, LogSource};
use gw_protocol::console::clean_line;
use gw_protocol::event::{ConsoleLine, ConsoleStream, FileEntry, ResultData};
use gw_protocol::limits::{
    MAX_CONSOLE_BATCH, MAX_CONSOLE_LINE_BYTES, MAX_LIST_ITEMS, MAX_NAME_BYTES,
};

use super::{CommandContext, Handler, HandlerRegistry, HandlerResult};
use crate::config::WovenConfig;
use crate::exec::{CommandError, codes};
use crate::paths::WovenPaths;
use crate::runtime::isolation::{GameAccount, IsolationConfig, IsolationMode};
use crate::state::ServerRecord;
use gw_shim::spec::MAX_STEP_INDEX;

/// The directory the shim keeps its console log in, relative to the server directory.
pub const STATE_DIR: &str = ".gameweaver";
/// File name of the shim's active console log; rolled files append `.1`, `.2`, ...
pub const CONSOLE_LOG: &str = "console.log";
/// Most text read from the end of a file to find its last lines.
const TAIL_WINDOW: u64 = 1024 * 1024;
/// Most text bytes in one `Logs` result, so the frame stays well below its cap.
const TAIL_BYTES: usize = 384 * 1024;

/// Stable error codes of this handler.
pub mod log_codes {
    /// The path is not a log of the server's definition.
    pub const NOT_ALLOWED: &str = "log_not_allowed";
    /// The file or directory does not exist.
    pub const NOT_FOUND: &str = "log_not_found";
    /// The file failed the trust checks.
    pub const UNTRUSTED: &str = "log_untrusted";
    /// The source is not available on this host.
    pub const UNAVAILABLE: &str = "log_unavailable";
    /// Reading failed.
    pub const IO: &str = "log_io";
}

/// Registers the `log_fetch` handler. On a host that isolates games, the handler is left out
/// when the game account cannot be found: reading without knowing the expected owner would
/// trust files the game wrote.
pub fn register_for_host(registry: &mut HandlerRegistry, paths: &WovenPaths, config: &WovenConfig) {
    let isolation = IsolationConfig::from_woven(paths, config);
    let owner = if isolation.mode == IsolationMode::Dedicated {
        let Some(owner) = game_owner() else {
            tracing::warn!("no game account; log files cannot be read");
            return;
        };
        Some(owner)
    } else {
        None
    };
    registry.register("log_fetch", Arc::new(LogFetch::new(owner, Os::current())));
}

#[cfg(unix)]
fn game_owner() -> Option<FileOwner> {
    GameAccount::lookup().ok().map(|a| a.owner())
}

#[cfg(windows)]
fn game_owner() -> Option<FileOwner> {
    GameAccount::lookup().ok().and_then(|a| a.owner().ok())
}

/// The `log_fetch` handler.
#[derive(Debug)]
pub struct LogFetch {
    owner: Option<FileOwner>,
    os: Os,
}

impl LogFetch {
    /// A handler. `owner` is the account that writes the logs; `None` reads
    /// them as files of Woven's own account (isolation `none`).
    pub const fn new(owner: Option<FileOwner>, os: Os) -> Self {
        Self { owner, os }
    }
}

impl Handler for LogFetch {
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        let (owner, os) = (self.owner.clone(), self.os);
        Box::pin(async move {
            let CommandKind::LogFetch {
                server_id,
                source,
                tail_lines,
            } = kind
            else {
                return Err(CommandError::new(
                    codes::UNSUPPORTED_COMMAND,
                    "not a log command",
                ));
            };
            let id = server_id.to_string();
            let record = ctx
                .state()
                .servers
                .get(&id)
                .await
                .map_err(|e| CommandError::state(&e))?
                .ok_or_else(|| {
                    CommandError::new(
                        codes::UNKNOWN_SERVER,
                        format!("server {id} is not managed by this host"),
                    )
                })?;
            let reader = LogReader { record, owner, os };
            tokio::task::spawn_blocking(move || reader.fetch(&source, tail_lines))
                .await
                .map_err(|e| CommandError::new(log_codes::IO, format!("log read failed: {e}")))?
                .map(Some)
        })
    }
}

/// Reads logs of one server; blocking.
#[derive(Debug)]
struct LogReader {
    record: ServerRecord,
    owner: Option<FileOwner>,
    os: Os,
}

fn fail(code: &'static str, message: impl Into<String>) -> CommandError {
    CommandError::new(code, message)
}

fn fs_error(error: &FsError) -> CommandError {
    match error {
        FsError::Untrusted { .. } => fail(log_codes::UNTRUSTED, error.to_string()),
        FsError::InvalidPath(_) | FsError::Link { .. } | FsError::IsDirectory { .. } => {
            fail(log_codes::NOT_ALLOWED, error.to_string())
        }
        FsError::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound => {
            fail(log_codes::NOT_FOUND, "the log does not exist")
        }
        _ => fail(log_codes::IO, error.to_string()),
    }
}

impl LogReader {
    fn fetch(&self, source: &LogSource, tail_lines: u32) -> Result<ResultData, CommandError> {
        match source {
            LogSource::Woven => Err(fail(
                log_codes::UNAVAILABLE,
                "Woven's own log is not served per server",
            )),
            LogSource::Console => self.tail(&format!("{STATE_DIR}/{CONSOLE_LOG}"), tail_lines),
            LogSource::File { path } => self.tail(path, tail_lines),
            LogSource::Directory { path } => self.list(path),
            LogSource::Chunk {
                path,
                offset,
                max_bytes,
            } => self.chunk(path, *offset, *max_bytes),
        }
    }

    fn definition(&self) -> Result<Definition, CommandError> {
        self.record.definition::<Definition>().map_err(|e| {
            fail(
                log_codes::NOT_ALLOWED,
                format!("the stored game definition is unreadable: {e}"),
            )
        })
    }

    /// The normalised path when the definition (or the shim) names it as a log file.
    fn allowed_file(&self, path: &str) -> Result<String, CommandError> {
        let path =
            validate_relative(path).map_err(|e| fail(log_codes::NOT_ALLOWED, e.to_string()))?;
        if is_console_log(&path) {
            return Ok(path);
        }
        let definition = self.definition()?;
        for resource in &definition.resources {
            let Some(own) = resource
                .path_for(self.os)
                .and_then(|p| validate_relative(p).ok())
            else {
                continue;
            };
            match resource.kind {
                ResourceType::LogFile if own == path => return Ok(path),
                ResourceType::LogPathRoot
                    if path
                        .strip_prefix(&own)
                        .and_then(|rest| rest.strip_prefix('/'))
                        .is_some_and(|name| !name.is_empty() && !name.contains('/')) =>
                {
                    return Ok(path);
                }
                _ => {}
            }
        }
        Err(fail(
            log_codes::NOT_ALLOWED,
            "the path is not a log of this game",
        ))
    }

    /// The normalised path when it is a log directory of the definition or the shim's.
    fn allowed_dir(&self, path: &str) -> Result<String, CommandError> {
        let path =
            validate_relative(path).map_err(|e| fail(log_codes::NOT_ALLOWED, e.to_string()))?;
        if is_console_dir(&path) {
            return Ok(path);
        }
        let definition = self.definition()?;
        let named = definition.resources.iter().any(|r| {
            r.kind == ResourceType::LogPathRoot
                && r.path_for(self.os)
                    .and_then(|p| validate_relative(p).ok())
                    .is_some_and(|own| own == path)
        });
        if named {
            Ok(path)
        } else {
            Err(fail(
                log_codes::NOT_ALLOWED,
                "the path is not a log directory of this game",
            ))
        }
    }

    fn root(&self) -> Result<Confined, CommandError> {
        Confined::open_root(Path::new(&self.record.install_dir)).map_err(|e| fs_error(&e))
    }

    fn open(&self, root: &Confined, rel: &str) -> Result<std::fs::File, CommandError> {
        match &self.owner {
            Some(owner) => root.open_read_untrusted(rel, owner),
            None => root.open_read(rel),
        }
        .map_err(|e| fs_error(&e))
    }

    fn list(&self, path: &str) -> Result<ResultData, CommandError> {
        let path = self.allowed_dir(path)?;
        let root = self.root()?;
        let dir = root.sub(&path).map_err(|e| fs_error(&e))?;
        let console_only = is_console_dir(&path);
        let mut entries = Vec::new();
        for item in dir.list_dir("").map_err(|e| fs_error(&e))? {
            if item.kind != EntryKind::File
                || item.name.len() > MAX_NAME_BYTES
                || item.name.chars().any(char::is_control)
                || (console_only && !is_console_log_name(&item.name))
            {
                continue;
            }
            let rel = format!("{path}/{}", item.name);
            let Ok(file) = self.open(&root, &rel) else {
                continue;
            };
            let Ok(meta) = file.metadata() else {
                continue;
            };
            entries.push(FileEntry {
                name: item.name,
                is_dir: false,
                size_bytes: meta.len(),
                modified_at: modified_ms(&meta),
            });
            if entries.len() >= MAX_LIST_ITEMS {
                break;
            }
        }
        Ok(ResultData::FileList { entries })
    }

    fn chunk(&self, path: &str, offset: u64, max_bytes: u32) -> Result<ResultData, CommandError> {
        let path = self.allowed_file(path)?;
        let root = self.root()?;
        let mut file = self.open(&root, &path)?;
        let len = file.metadata().map_err(io_error)?.len();
        file.seek(SeekFrom::Start(offset)).map_err(io_error)?;
        let mut data = Vec::new();
        file.take(u64::from(max_bytes))
            .read_to_end(&mut data)
            .map_err(io_error)?;
        let end = offset.saturating_add(u64::try_from(data.len()).unwrap_or(u64::MAX));
        Ok(ResultData::FileContent {
            data_base64: b64::encode(&data),
            eof: end >= len,
        })
    }

    fn tail(&self, path: &str, lines: u32) -> Result<ResultData, CommandError> {
        let path = self.allowed_file(path)?;
        let root = self.root()?;
        let mut file = self.open(&root, &path)?;
        let meta = file.metadata().map_err(io_error)?;
        let len = meta.len();
        let start = len.saturating_sub(TAIL_WINDOW);
        file.seek(SeekFrom::Start(start)).map_err(io_error)?;
        let mut data = Vec::new();
        file.take(TAIL_WINDOW)
            .read_to_end(&mut data)
            .map_err(io_error)?;
        let mut text = String::from_utf8_lossy(&data).into_owned();
        if start > 0 {
            // The window began inside a line.
            match text.find('\n') {
                Some(at) => text.drain(..=at).for_each(drop),
                None => text.clear(),
            }
        }
        let wanted = usize::try_from(lines)
            .unwrap_or(usize::MAX)
            .min(MAX_CONSOLE_BATCH);
        let fallback_at = modified_ms(&meta);
        let console = is_console_log(&path);
        let mut taken: Vec<ConsoleLine> = text
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with("#gw-console"))
            .rev()
            .take(wanted)
            .map(|line| {
                if console {
                    console_line(line, fallback_at)
                } else {
                    plain_line(line, fallback_at)
                }
            })
            .collect();
        taken.reverse();
        let mut total = 0_usize;
        let mut keep = taken.len();
        for (index, line) in taken.iter().enumerate().rev() {
            total += line.text.len();
            if total > TAIL_BYTES {
                keep = taken.len() - index - 1;
                break;
            }
        }
        let skip = taken.len() - keep;
        Ok(ResultData::Logs {
            lines: taken.split_off(skip),
        })
    }
}

#[allow(clippy::needless_pass_by_value)] // used as a `map_err` callback
fn io_error(error: std::io::Error) -> CommandError {
    fail(log_codes::IO, error.to_string())
}

fn modified_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// `.gameweaver` and the launch step directories `.gameweaver/s<n>` (n = 1 to
/// [`MAX_STEP_INDEX`]): where the shims keep their console logs.
fn is_console_dir(path: &str) -> bool {
    let Some(rest) = path.strip_prefix(STATE_DIR) else {
        return false;
    };
    match rest.strip_prefix("/s") {
        None => rest.is_empty(),
        Some(index) => {
            index.len() == 1
                && index
                    .parse::<u8>()
                    .is_ok_and(|n| (1..=MAX_STEP_INDEX).contains(&n))
        }
    }
}

/// A console log file of a shim: `console.log` or a rolled `console.log.<n>` in
/// [`is_console_dir`].
fn is_console_log(path: &str) -> bool {
    path.rsplit_once('/')
        .is_some_and(|(dir, name)| is_console_dir(dir) && is_console_log_name(name))
}

fn is_console_log_name(name: &str) -> bool {
    match name.strip_prefix(CONSOLE_LOG) {
        Some("") => true,
        Some(rest) => rest.strip_prefix('.').is_some_and(|n| {
            !n.is_empty() && n.len() <= 3 && n.bytes().all(|b| b.is_ascii_digit())
        }),
        None => false,
    }
}

fn plain_line(text: &str, at: i64) -> ConsoleLine {
    ConsoleLine {
        at,
        stream: ConsoleStream::Stdout,
        text: clean_line(text, MAX_CONSOLE_LINE_BYTES),
    }
}

/// A line of the shim's console log: `<seq>\t<o|e>\t<unix ms>\t<text>`; anything else is
/// shown as plain text.
fn console_line(line: &str, fallback_at: i64) -> ConsoleLine {
    let mut parts = line.splitn(4, '\t');
    if let (Some(seq), Some(stream), Some(at), Some(text)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
        && seq.bytes().all(|b| b.is_ascii_digit())
        && let Ok(at) = at.parse::<i64>()
    {
        return ConsoleLine {
            at,
            stream: if stream == "e" {
                ConsoleStream::Stderr
            } else {
                ConsoleStream::Stdout
            },
            text: clean_line(text, MAX_CONSOLE_LINE_BYTES),
        };
    }
    plain_line(line, fallback_at)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn record(dir: &Path, definition: &serde_json::Value) -> ServerRecord {
        ServerRecord {
            server_id: uuid::Uuid::new_v4().to_string(),
            game_id: "game".into(),
            install_dir: dir.to_string_lossy().into_owned(),
            desired_state: "stopped".into(),
            actual_state: "stopped".into(),
            build_version: None,
            definition_json: definition.to_string(),
            config_hash: String::new(),
            updated_at: 0,
        }
    }

    fn reader(dir: &Path) -> LogReader {
        let definition = serde_json::json!({
            "schema_version": 1,
            "resources": [
                { "key": "log_dir", "kind": "log_path_root", "content": "ignore",
                  "path_linux": "logs", "path_windows": "logs" },
                { "key": "main", "kind": "log_file", "content": "ignore",
                  "path_linux": "server.log", "path_windows": "server.log" },
                { "key": "cfg", "kind": "config_file", "content": "raw",
                  "path_linux": "secret.cfg", "path_windows": "secret.cfg" }
            ]
        });
        LogReader {
            record: record(dir, &definition),
            owner: None,
            os: Os::current(),
        }
    }

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("logs")).unwrap();
        std::fs::create_dir_all(dir.path().join(STATE_DIR)).unwrap();
        std::fs::write(dir.path().join("secret.cfg"), "password=hunter2\n").unwrap();
        std::fs::write(dir.path().join("logs").join("a.log"), "one\ntwo\n").unwrap();
        let many = (1..=500)
            .map(|n| format!("line {n}\n"))
            .collect::<Vec<_>>()
            .concat();
        std::fs::write(dir.path().join("server.log"), many).unwrap();
        dir
    }

    fn lines(result: ResultData) -> Vec<String> {
        match result {
            ResultData::Logs { lines } => lines.into_iter().map(|l| l.text).collect(),
            other => panic!("not logs: {other:?}"),
        }
    }

    #[test]
    fn only_paths_of_the_definition_are_served() {
        let dir = tree();
        let reader = reader(dir.path());
        for bad in [
            "secret.cfg",
            "../secret.cfg",
            "logs",
            "logs/sub/a.log",
            "logs/../secret.cfg",
            "/etc/passwd",
            ".gameweaver/other.json",
            ".gameweaver/console.log.x",
        ] {
            let error = reader
                .fetch(
                    &LogSource::File {
                        path: bad.to_owned(),
                    },
                    10,
                )
                .unwrap_err();
            assert_eq!(error.code, log_codes::NOT_ALLOWED, "{bad}");
        }
        assert!(
            reader
                .fetch(
                    &LogSource::Directory {
                        path: ".".to_owned()
                    },
                    0
                )
                .is_err()
        );
        assert_eq!(
            reader
                .fetch(
                    &LogSource::Directory {
                        path: "secret.cfg".to_owned()
                    },
                    0
                )
                .unwrap_err()
                .code,
            log_codes::NOT_ALLOWED
        );
        let ok = reader
            .fetch(
                &LogSource::File {
                    path: "logs/a.log".to_owned(),
                },
                10,
            )
            .unwrap();
        assert_eq!(lines(ok), ["one", "two"]);
    }

    #[test]
    fn tail_returns_at_most_the_requested_last_lines() {
        let dir = tree();
        let reader = reader(dir.path());
        let result = reader
            .fetch(
                &LogSource::File {
                    path: "server.log".to_owned(),
                },
                100,
            )
            .unwrap();
        let got = lines(result);
        assert_eq!(got.len(), 100);
        assert_eq!(got.first().map(String::as_str), Some("line 401"));
        assert_eq!(got.last().map(String::as_str), Some("line 500"));
    }

    #[test]
    fn the_console_log_is_parsed_and_its_header_skipped() {
        let dir = tree();
        let log = "#gw-console v1 launch=abc\n1\to\t1700000000000\thello\x07 world\n2\te\t1700000000001\tboom\n";
        std::fs::write(dir.path().join(STATE_DIR).join(CONSOLE_LOG), log).unwrap();
        let reader = reader(dir.path());
        let ResultData::Logs { lines } = reader.fetch(&LogSource::Console, 50).unwrap() else {
            panic!("not logs");
        };
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "hello world");
        assert_eq!(lines[0].at, 1_700_000_000_000);
        assert_eq!(lines[1].stream, ConsoleStream::Stderr);
    }

    #[test]
    fn directories_list_only_regular_files_and_the_console_files() {
        let dir = tree();
        std::fs::create_dir(dir.path().join("logs").join("nested")).unwrap();
        std::fs::write(dir.path().join(STATE_DIR).join("console.log.1"), "x").unwrap();
        std::fs::write(dir.path().join(STATE_DIR).join("last-exit.json"), "{}").unwrap();
        let reader = reader(dir.path());
        let ResultData::FileList { entries } = reader
            .fetch(
                &LogSource::Directory {
                    path: "logs".to_owned(),
                },
                0,
            )
            .unwrap()
        else {
            panic!("not a list");
        };
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "a.log");
        assert_eq!(entries[0].size_bytes, 8);
        let ResultData::FileList { entries } = reader
            .fetch(
                &LogSource::Directory {
                    path: STATE_DIR.to_owned(),
                },
                0,
            )
            .unwrap()
        else {
            panic!("not a list");
        };
        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["console.log.1"]);
    }

    #[test]
    fn chunks_continue_until_the_end() {
        let dir = tree();
        let reader = reader(dir.path());
        let mut collected = Vec::new();
        let mut offset = 0;
        loop {
            let ResultData::FileContent { data_base64, eof } = reader
                .fetch(
                    &LogSource::Chunk {
                        path: "logs/a.log".to_owned(),
                        offset,
                        max_bytes: 3,
                    },
                    0,
                )
                .unwrap()
            else {
                panic!("not content");
            };
            let bytes = b64::decode(&data_base64).unwrap();
            offset += bytes.len() as u64;
            collected.extend(bytes);
            if eof {
                break;
            }
        }
        assert_eq!(collected, b"one\ntwo\n");
    }

    #[test]
    fn a_missing_log_is_reported_as_not_found() {
        let dir = tree();
        let reader = reader(dir.path());
        let error = reader
            .fetch(
                &LogSource::File {
                    path: "logs/none.log".to_owned(),
                },
                5,
            )
            .unwrap_err();
        assert_eq!(error.code, log_codes::NOT_FOUND);
    }

    #[test]
    fn launch_step_console_logs_are_served_from_their_step_directories_only() {
        let dir = tree();
        let step_dir = dir.path().join(STATE_DIR).join("s2");
        std::fs::create_dir_all(&step_dir).unwrap();
        std::fs::write(
            step_dir.join(CONSOLE_LOG),
            "#gw-console v1 launch=abc\n1\to\t1700000000000\tdb ready\n",
        )
        .unwrap();
        std::fs::write(step_dir.join("console.log.1"), "1\to\t1\told\n").unwrap();
        std::fs::write(step_dir.join("last-exit.json"), "{}").unwrap();
        let reader = reader(dir.path());
        let tail = reader
            .fetch(
                &LogSource::File {
                    path: ".gameweaver/s2/console.log".to_owned(),
                },
                10,
            )
            .unwrap();
        assert_eq!(lines(tail), ["db ready"]);
        let ResultData::FileList { entries } = reader
            .fetch(
                &LogSource::Directory {
                    path: ".gameweaver/s2".to_owned(),
                },
                0,
            )
            .unwrap()
        else {
            panic!("not a list");
        };
        let mut names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["console.log", "console.log.1"]);
        // The step directories do not show up in the primary's console listing.
        let ResultData::FileList { entries } = reader
            .fetch(
                &LogSource::Directory {
                    path: STATE_DIR.to_owned(),
                },
                0,
            )
            .unwrap()
        else {
            panic!("not a list");
        };
        assert!(entries.is_empty(), "{entries:?}");

        for bad in [
            ".gameweaver/s0/console.log",
            ".gameweaver/s4/console.log",
            ".gameweaver/s10/console.log",
            ".gameweaver/S2/console.log",
            ".gameweaver/s2x/console.log",
            ".gameweaver/s2/last-exit.json",
            ".gameweaver/s2/s1/console.log",
            ".gameweaver/s2/../../secret.cfg",
            "logs/s2/console.log",
        ] {
            let error = reader
                .fetch(
                    &LogSource::File {
                        path: bad.to_owned(),
                    },
                    10,
                )
                .unwrap_err();
            assert_eq!(error.code, log_codes::NOT_ALLOWED, "{bad}");
        }
        for bad in [".gameweaver/s0", ".gameweaver/s4", ".gameweaver/s2/x", "s2"] {
            let error = reader
                .fetch(
                    &LogSource::Directory {
                        path: bad.to_owned(),
                    },
                    0,
                )
                .unwrap_err();
            assert_eq!(error.code, log_codes::NOT_ALLOWED, "{bad}");
        }
    }

    #[test]
    fn console_file_names_are_exact() {
        for good in ["console.log", "console.log.1", "console.log.12"] {
            assert!(is_console_log_name(good), "{good}");
        }
        for bad in [
            "console.logs",
            "console.log.",
            "console.log.a",
            "xconsole.log",
            "console.log.1234",
        ] {
            assert!(!is_console_log_name(bad), "{bad}");
        }
    }
}
