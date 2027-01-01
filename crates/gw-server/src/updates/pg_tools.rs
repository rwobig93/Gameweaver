//! The PostgreSQL client tools (`pg_dump`, `pg_restore`) for snapshots and restores.
//!
//! They run only from locations a compromised service cannot change: `updates.pg_bin_dir`
//! from the boot config (never a runtime setting), else the `PATH` entries that qualify. A
//! tool counts only when the file and every directory above it are owned by root (Linux) or
//! `SYSTEM`, Administrators or `TrustedInstaller` (Windows) and none of them is writable by the
//! service account; anything else counts as missing. The check runs at start-up and again
//! before each use.
//!
//! Connections never put the password on the command line: the tools get the host, port,
//! user and database through `PG*` variables and the password through a 0600 `PGPASSFILE`
//! that is deleted after use.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use gw_common::fs_meta::FileOwner;
use serde::Serialize;

/// How long `--version` may take.
const VERSION_TIMEOUT: Duration = Duration::from_secs(15);
/// Longest stderr kept from a failed tool run.
const MAX_STDERR: usize = 4096;

/// A client tool that is missing, untrusted or of a version that cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PgToolProblem {
    /// `pg_dump` or `pg_restore`.
    pub tool: String,
    /// What is wrong.
    pub reason: String,
    /// The major version found, when the tool ran.
    #[schema(required = true)]
    pub found_major: Option<u32>,
    /// The major version needed (the server's).
    #[schema(required = true)]
    pub required_major: Option<u32>,
}

/// Usable client tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgTools {
    /// `pg_dump`.
    pub pg_dump: PathBuf,
    /// `pg_restore`.
    pub pg_restore: PathBuf,
    /// The lower of the two major versions.
    pub major: u32,
}

/// The PostgreSQL major of `server_version_num` (`160002` is 16).
pub fn server_major(version_num: i64) -> u32 {
    u32::try_from(version_num / 10_000).unwrap_or(0)
}

/// The major version in `pg_dump --version` output such as `pg_dump (PostgreSQL) 16.2`.
pub fn parse_major(output: &str) -> Option<u32> {
    let line = output.lines().next()?;
    let number = line
        .split_whitespace()
        .find(|word| word.chars().next().is_some_and(|c| c.is_ascii_digit()))?;
    number.split('.').next()?.parse().ok()
}

/// What the tools are needed for, which decides the versions accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolUse {
    /// A dump that may be restored into a newer server (`gw-server backup`): the server's
    /// version or newer.
    Dump,
    /// A dump that must restore into the same server (updates and restores): see
    /// [`restore_problem`].
    Restore,
}

/// Why tools of major `tools` cannot restore into a server of major `server`, or `None`
/// when they can. From version 17 on `pg_restore` sets `transaction_timeout`, which a server
/// of version 16 or older rejects.
pub fn restore_problem(tools: u32, server: u32) -> Option<String> {
    let needed = match server {
        17.. => format!("version {server} or newer is needed"),
        16 => "version 16 is needed".to_owned(),
        _ => format!("a version from {server} to 16 is needed"),
    };
    if tools < server {
        Some(format!(
            "is version {tools}, older than the database server (version {server}); {needed}"
        ))
    } else if tools >= 17 && server <= 16 {
        Some(format!(
            "is version {tools}, which cannot restore into the database server (version {server}); {needed}"
        ))
    } else {
        None
    }
}

/// Finds trusted tools of a version fit for `usage`. `required_major` is the server's major;
/// `None` skips the version comparison (no server to compare with).
pub fn find(
    bin_dir: Option<&Path>,
    required_major: Option<u32>,
    usage: ToolUse,
) -> Result<PgTools, PgToolProblem> {
    let owners = super::trusted_owners();
    let probe = |tool: &str| {
        let path = locate(tool, bin_dir, &owners)?;
        let major = version_of(&path).ok_or_else(|| PgToolProblem {
            tool: tool.into(),
            reason: format!("{} --version gave no version", path.display()),
            found_major: None,
            required_major,
        })?;
        Ok((path, major))
    };
    check_versions(
        probe("pg_dump")?,
        probe("pg_restore")?,
        required_major,
        usage,
    )
}

/// Applies the version rule of `usage` to `pg_dump` and `pg_restore`, each with its major.
pub fn check_versions(
    pg_dump: (PathBuf, u32),
    pg_restore: (PathBuf, u32),
    required_major: Option<u32>,
    usage: ToolUse,
) -> Result<PgTools, PgToolProblem> {
    for (tool, (path, major)) in [("pg_dump", &pg_dump), ("pg_restore", &pg_restore)] {
        let problem = required_major.and_then(|server| match usage {
            ToolUse::Dump => (*major < server).then(|| {
                format!("is version {major}, older than the database server (version {server})")
            }),
            ToolUse::Restore => restore_problem(*major, server),
        });
        if let Some(problem) = problem {
            return Err(PgToolProblem {
                tool: tool.into(),
                reason: format!("{} {problem}", path.display()),
                found_major: Some(*major),
                required_major,
            });
        }
    }
    Ok(PgTools {
        major: pg_dump.1.min(pg_restore.1),
        pg_dump: pg_dump.0,
        pg_restore: pg_restore.0,
    })
}

fn exe_name(tool: &str) -> String {
    if cfg!(windows) {
        format!("{tool}.exe")
    } else {
        tool.to_owned()
    }
}

fn locate(
    tool: &str,
    bin_dir: Option<&Path>,
    owners: &[FileOwner],
) -> Result<PathBuf, PgToolProblem> {
    let missing = |reason: String| PgToolProblem {
        tool: tool.into(),
        reason,
        found_major: None,
        required_major: None,
    };
    let name = exe_name(tool);
    if let Some(dir) = bin_dir {
        let path = dir.join(&name);
        if !path.is_file() {
            return Err(missing(format!("{} does not exist", path.display())));
        }
        trusted(&path, owners).map_err(missing)?;
        return Ok(path);
    }
    let mut last = format!("{tool} is not on PATH and updates.pg_bin_dir is not set");
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        if !dir.is_absolute() {
            continue;
        }
        let path = dir.join(&name);
        if !path.is_file() {
            continue;
        }
        match trusted(&path, owners) {
            Ok(()) => return Ok(path),
            Err(reason) => last = reason,
        }
    }
    Err(missing(last))
}

/// Whether `path` and every directory above it are owned by `owners` and not writable by
/// this process's account.
pub fn trusted(path: &Path, owners: &[FileOwner]) -> Result<(), String> {
    let real = std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut current = Some(real.as_path());
    while let Some(entry) = current {
        check_entry(entry, owners, entry == real.as_path())?;
        current = entry.parent();
    }
    Ok(())
}

#[cfg(unix)]
fn check_entry(path: &Path, owners: &[FileOwner], _is_file: bool) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !owners.contains(&FileOwner::from_uid(meta.uid())) {
        return Err(format!("{} is not owned by root", path.display()));
    }
    // The sticky bit on a world-writable directory such as /tmp does not stop renames of
    // root-owned entries by root only; refuse every group- or world-writable entry.
    if meta.mode() & 0o022 != 0 {
        return Err(format!("{} is writable by group or others", path.display()));
    }
    Ok(())
}

#[cfg(windows)]
fn check_entry(path: &Path, owners: &[FileOwner], is_file: bool) -> Result<(), String> {
    let file = open_for_owner(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let owner = gw_common::fs_meta::owner(&file).map_err(|e| format!("{}: {e}", path.display()))?;
    if !owners.contains(&owner) {
        return Err(format!(
            "{} is not owned by SYSTEM, Administrators or TrustedInstaller",
            path.display()
        ));
    }
    let writable = if is_file {
        std::fs::OpenOptions::new().append(true).open(path).is_ok()
    } else {
        dir_writable(path)
    };
    if writable {
        return Err(format!(
            "{} is writable by the service account",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn open_for_owner(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_FLAG_BACKUP_SEMANTICS opens directories; READ_CONTROL reads the owner.
    std::fs::OpenOptions::new()
        .access_mode(0x0002_0000)
        .custom_flags(0x0200_0000)
        .open(path)
}

#[cfg(windows)]
fn dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".gw-write-probe-{}", gw_db::new_id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

#[cfg(not(any(unix, windows)))]
fn check_entry(_path: &Path, _owners: &[FileOwner], _is_file: bool) -> Result<(), String> {
    Err("unsupported platform".into())
}

fn version_of(path: &Path) -> Option<u32> {
    let mut command = Command::new(path);
    command.arg("--version").env_clear();
    let output =
        gw_update_helper::platform::output_bounded(command, VERSION_TIMEOUT, "--version").ok()?;
    parse_major(&output)
}

/// Where and as whom the tools connect, taken from the database URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgConnection {
    host: Option<String>,
    port: Option<u16>,
    user: Option<String>,
    password: Option<String>,
    database: Option<String>,
    sslmode: String,
}

impl PgConnection {
    /// Parses a `postgres://` URL; `None` when it is not one.
    pub fn from_url(url: &str) -> Option<Self> {
        let parsed = gw_common::net::Url::parse(url).ok()?;
        if !matches!(parsed.scheme(), "postgres" | "postgresql") {
            return None;
        }
        let decode = percent_decode;
        let mut host = parsed
            .host_str()
            .filter(|h| !h.is_empty())
            .map(str::to_owned);
        let mut port = parsed.port();
        let mut user = Some(decode(parsed.username())).filter(|u| !u.is_empty());
        let mut database =
            Some(decode(parsed.path().trim_start_matches('/'))).filter(|d| !d.is_empty());
        let mut sslmode = "require".to_owned();
        for (key, value) in parsed.query_pairs() {
            match key.as_ref() {
                "host" => host = Some(value.into_owned()),
                "port" => port = value.parse().ok(),
                "user" => user = Some(value.into_owned()),
                "dbname" => database = Some(value.into_owned()),
                "sslmode" => sslmode = value.into_owned(),
                _ => {}
            }
        }
        Some(Self {
            host,
            port,
            user,
            password: parsed.password().map(decode),
            database,
            sslmode,
        })
    }

    /// The database name, or the user name libpq would default to.
    pub fn database_name(&self) -> Option<String> {
        self.database.clone().or_else(|| self.user.clone())
    }

    /// The `PG*` variables for the tools, with `PGPASSFILE` pointing at `passfile`.
    fn env(&self, passfile: Option<&Path>) -> Vec<(String, String)> {
        let mut env = vec![
            ("PGSSLMODE".to_owned(), self.sslmode.clone()),
            ("PGAPPNAME".to_owned(), "gameweaver-update".to_owned()),
            ("PGCONNECT_TIMEOUT".to_owned(), "30".to_owned()),
        ];
        let mut put = |name: &str, value: &Option<String>| {
            if let Some(value) = value {
                env.push((name.to_owned(), value.clone()));
            }
        };
        put("PGHOST", &self.host);
        put("PGPORT", &self.port.map(|p| p.to_string()));
        put("PGUSER", &self.user);
        put("PGDATABASE", &self.database);
        if let Some(file) = passfile {
            env.push(("PGPASSFILE".to_owned(), file.to_string_lossy().into_owned()));
        }
        env
    }

    /// Writes a 0600 password file in `dir` (only when the URL has a password), runs `f` with
    /// the connection variables and deletes the file again.
    pub fn with_env<T>(
        &self,
        dir: &Path,
        f: impl FnOnce(&[(String, String)]) -> Result<T, String>,
    ) -> Result<T, String> {
        let Some(password) = &self.password else {
            return f(&self.env(None));
        };
        let path = dir.join(format!(".pgpass-{}", gw_db::new_id()));
        let result = (|| {
            let mut file = super::create_private_file(&path)
                .map_err(|e| format!("cannot create the password file: {e}"))?;
            let line = format!("*:*:*:*:{}\n", escape_passfile(password));
            file.write_all(line.as_bytes())
                .map_err(|e| format!("cannot write the password file: {e}"))?;
            drop(file);
            f(&self.env(Some(&path)))
        })();
        let _ = std::fs::remove_file(&path);
        result
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = bytes.get(i + 1..i + 3)
            && let Ok(hex) = std::str::from_utf8(hex)
            && let Ok(value) = u8::from_str_radix(hex, 16)
        {
            out.push(value);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn escape_passfile(text: &str) -> String {
    text.replace('\\', "\\\\").replace(':', "\\:")
}

/// Runs `program` with `args` and `env` (the environment is cleared first) and fails with
/// the tail of its stderr. Killed after `timeout`.
pub fn run(
    program: &Path,
    args: &[String],
    env: &[(String, String)],
    timeout: Duration,
) -> Result<(), String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if let Some(root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", root);
    }
    let name = program
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot start {name}: {e}"))?;
    let mut stderr = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut text = Vec::new();
        if let Some(err) = stderr.as_mut() {
            let mut buf = [0u8; 4096];
            while let Ok(n) = err.read(&mut buf) {
                if n == 0 {
                    break;
                }
                text.extend_from_slice(&buf[..n]);
                if text.len() > MAX_STDERR * 4 {
                    text.drain(..text.len() - MAX_STDERR);
                }
            }
        }
        text
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{name} did not finish in time"));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(format!("waiting for {name} failed: {e}")),
        }
    };
    let stderr = reader.join().unwrap_or_default();
    if status.success() {
        return Ok(());
    }
    let tail = String::from_utf8_lossy(&stderr[stderr.len().saturating_sub(MAX_STDERR)..])
        .trim()
        .to_owned();
    Err(format!("{name} failed ({status}): {tail}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_parse() {
        assert_eq!(parse_major("pg_dump (PostgreSQL) 16.2\n"), Some(16));
        assert_eq!(
            parse_major("pg_restore (PostgreSQL) 17.0 (Ubuntu 17.0-1.pgdg24.04+1)"),
            Some(17)
        );
        assert_eq!(parse_major("pg_dump (PostgreSQL) 9.6.24"), Some(9));
        assert_eq!(parse_major("nonsense"), None);
        assert_eq!(server_major(160_002), 16);
        assert_eq!(server_major(90_624), 9);
    }

    #[test]
    fn which_tools_restore_into_which_server() {
        // (server, tools, restores)
        for (server, tools, restores) in [
            (14, 16, true),
            (16, 15, false),
            (16, 16, true),
            (16, 17, false),
            (16, 19, false),
            (17, 17, true),
            (17, 19, true),
            (19, 17, false),
            (19, 19, true),
        ] {
            let problem = restore_problem(tools, server);
            assert_eq!(
                problem.is_none(),
                restores,
                "server {server}, tools {tools}: {problem:?}"
            );
        }
        let newer = restore_problem(17, 16).unwrap();
        assert!(
            newer.contains("is version 17") && newer.contains("version 16 is needed"),
            "{newer}"
        );
        assert!(!newer.contains("older"), "{newer}");
    }

    #[test]
    fn a_backup_takes_newer_tools_that_a_restore_refuses() {
        let tools = |dump: u32, restore: u32, usage| {
            check_versions(
                ("pg_dump".into(), dump),
                ("pg_restore".into(), restore),
                Some(16),
                usage,
            )
        };
        assert_eq!(tools(19, 19, ToolUse::Dump).unwrap().major, 19);
        assert_eq!(
            tools(15, 16, ToolUse::Dump).unwrap_err().found_major,
            Some(15)
        );
        let problem = tools(16, 17, ToolUse::Restore).unwrap_err();
        assert_eq!(problem.tool, "pg_restore");
        assert_eq!(
            (problem.found_major, problem.required_major),
            (Some(17), Some(16))
        );
    }

    #[test]
    fn connection_comes_from_the_url_and_never_the_password_in_env() {
        let url = [
            "postgres://gw:",
            "p%3Ass",
            "@db.example:5433/gameweaver?sslmode=verify-full",
        ]
        .concat();
        let conn = PgConnection::from_url(&url).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let seen = conn
            .with_env(dir.path(), |env| {
                let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
                assert_eq!(get("PGHOST").as_deref(), Some("db.example"));
                assert_eq!(get("PGPORT").as_deref(), Some("5433"));
                assert_eq!(get("PGUSER").as_deref(), Some("gw"));
                assert_eq!(get("PGDATABASE").as_deref(), Some("gameweaver"));
                assert_eq!(get("PGSSLMODE").as_deref(), Some("verify-full"));
                assert!(env.iter().all(|(_, v)| !v.contains("p:ss")));
                let file = get("PGPASSFILE").unwrap();
                let text = std::fs::read_to_string(&file).unwrap();
                assert_eq!(text, "*:*:*:*:p\\:ss\n");
                Ok(PathBuf::from(file))
            })
            .unwrap();
        assert!(!seen.exists(), "the password file is deleted after use");
        assert!(PgConnection::from_url("sqlite:///x.db").is_none());
    }

    #[test]
    fn a_missing_bin_dir_tool_is_a_problem() {
        let dir = tempfile::tempdir().unwrap();
        let problem = find(Some(dir.path()), Some(16), ToolUse::Dump).unwrap_err();
        assert_eq!(problem.tool, "pg_dump");
        assert!(
            problem.reason.contains("does not exist"),
            "{}",
            problem.reason
        );
    }

    #[cfg(unix)]
    #[test]
    fn tools_in_a_directory_the_service_owns_are_untrusted() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("pg_dump");
        std::fs::write(&tool, "#!/bin/sh\necho 'pg_dump (PostgreSQL) 99.0'\n").unwrap();
        let problem = find(Some(dir.path()), Some(16), ToolUse::Dump).unwrap_err();
        assert!(
            problem.reason.contains("not owned by root"),
            "{}",
            problem.reason
        );
    }

    #[cfg(windows)]
    #[test]
    fn tools_in_a_directory_the_service_can_write_are_untrusted() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("pg_dump.exe");
        std::fs::write(&tool, b"MZ").unwrap();
        let problem = find(Some(dir.path()), Some(16), ToolUse::Dump).unwrap_err();
        assert!(
            problem.reason.contains("not owned by") || problem.reason.contains("writable"),
            "{}",
            problem.reason
        );
    }
}
