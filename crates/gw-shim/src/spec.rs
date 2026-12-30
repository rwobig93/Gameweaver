//! The launch spec: everything the shim needs to run one launch of a game server.
//!
//! Woven writes the spec file before the launch (read-only to the game user) and starts the
//! shim with `gw-shim --server <id> --spec <path>`. The per-launch IPC secret is never in the
//! spec, argv or environment: on Linux it comes from the unit's credential `ipc-secret`, on
//! Windows from an inherited pipe handle.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::protocol::valid_stdin_line;

/// Spec format version this build reads and writes.
pub const SPEC_VERSION: u32 = 1;
/// Largest spec file the shim reads.
pub const MAX_SPEC_BYTES: u64 = 1024 * 1024;
/// Directory inside the server dir for the console log and the exit record.
pub const STATE_DIR: &str = ".gameweaver";

const MAX_ARGS: usize = 512;
const MAX_ARG_BYTES: usize = 8192;
const MAX_ENV: usize = 256;
const MAX_ENV_NAME: usize = 128;
const MAX_ENV_VALUE: usize = 32 * 1024;
const MAX_ENDPOINT: usize = 512;
const MAX_GRACEFUL_SECS: u32 = 3600;

/// The signal of a [`StopMethod::Signal`] stop on Linux.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopSignal {
    /// SIGTERM.
    #[default]
    Sigterm,
    /// SIGINT.
    Sigint,
}

/// How the shim asks the game to stop.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopMethod {
    /// The signal to the game's process group (Linux) or `CTRL_BREAK_EVENT` to it (Windows).
    /// Windows has no Ctrl+C for one group: it disables it in a new one, and
    /// `GenerateConsoleCtrlEvent` sends it only to every process of the console, the shim too.
    #[default]
    Signal,
    /// Write `command` and a newline to the game's stdin.
    Stdin,
}

/// The graceful stop. A definition's RCON stop is run by Woven; its spec here is `signal`,
/// used when the unit or the host stops the shim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StopSpec {
    /// Stop method.
    #[serde(default)]
    pub method: StopMethod,
    /// Single-line command for `stdin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Lines for `stdin` before `command`, at most [`MAX_STOP_BEFORE`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<String>,
    /// Seconds between the last of `before` and `command`, as part of the graceful timeout.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub wait_secs: u32,
    /// Signal for `signal`; without a meaning on Windows.
    #[serde(default)]
    pub signal: StopSignal,
    /// Seconds the game gets before the shim kills it. The unit's `TimeoutStopSec` must be
    /// longer.
    pub graceful_timeout_secs: u32,
}

/// Most lines before the stop command.
pub const MAX_STOP_BEFORE: usize = 4;

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes a reference"
)]
fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// Console log limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogLimits {
    /// Size at which `console.log` rolls over.
    #[serde(default = "default_max_file_bytes")]
    pub max_file_bytes: u64,
    /// Files kept: `console.log`, `console.log.1`, ...
    #[serde(default = "default_files")]
    pub files: u32,
    /// Lines kept in memory for replay.
    #[serde(default = "default_ring_lines")]
    pub ring_lines: usize,
}

const fn default_max_file_bytes() -> u64 {
    10 * 1024 * 1024
}

const fn default_files() -> u32 {
    3
}

const fn default_ring_lines() -> usize {
    5000
}

impl Default for LogLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: default_max_file_bytes(),
            files: default_files(),
            ring_lines: default_ring_lines(),
        }
    }
}

/// One launch of one game server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchSpec {
    /// Must be [`SPEC_VERSION`].
    pub version: u32,
    /// The server; must match `--server`.
    pub server_id: Uuid,
    /// This launch; must match the runtime record.
    pub launch_id: Uuid,
    /// Absolute path of the game executable. Run directly, never through a shell.
    pub program: PathBuf,
    /// Arguments, one per entry.
    #[serde(default)]
    pub args: Vec<String>,
    /// Absolute working directory.
    pub cwd: PathBuf,
    /// Absolute server directory; the console log and `last-exit.json` live in its
    /// `.gameweaver` subdirectory.
    pub server_dir: PathBuf,
    /// Environment of the game. The shim's own environment is not passed on.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Names copied from the shim's environment when set (for example `SystemRoot` on
    /// Windows, which networking needs). Values in `env` win.
    #[serde(default)]
    pub inherit_env: Vec<String>,
    /// Graceful stop.
    pub stop: StopSpec,
    /// Console log limits.
    #[serde(default)]
    pub log: LogLimits,
    /// Woven's runtime endpoint: a Unix socket path, or a `\\.\pipe\` name on Windows.
    pub ipc_endpoint: String,
    /// Set for a launch step other than the server's primary one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<SpecStep>,
}

/// Highest start-order index of a launch step besides the primary.
pub const MAX_STEP_INDEX: u8 = 3;

/// A launch step that runs besides the server's primary step under its own shim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpecStep {
    /// Position in start order, 1 to [`MAX_STEP_INDEX`]: the shim runs as `--server
    /// <id>-s<index>` and keeps its console log and exit record in `.gameweaver/s<index>`.
    pub index: u8,
    /// The launch step key from the game definition (1 to 64 characters of `A-Z`, `a-z`,
    /// `0-9`, `_`, `-` and `.`); for logs and Woven's records only, never part of a path.
    pub key: String,
    /// The id the shim attaches to Woven with and records its exit under, instead of the
    /// server id.
    pub channel_id: Uuid,
}

/// The instance name of a launch: `<server id>` for the primary step, `<server id>-s<index>`
/// for other steps. It names the Linux unit instance and the Windows job.
pub fn instance_name(server_id: Uuid, step: Option<u8>) -> String {
    match step {
        None => server_id.as_hyphenated().to_string(),
        Some(index) => format!("{}-s{index}", server_id.as_hyphenated()),
    }
}

/// Parses an instance name: the lowercase hyphenated server id, optionally followed by
/// `-s1` to `-s3`. Every other form is refused.
pub fn parse_instance(name: &str) -> Option<(Uuid, Option<u8>)> {
    let (id, step) = match name.len() {
        36 => (name, None),
        39 => {
            let (id, suffix) = name.split_at(36);
            let index = suffix.strip_prefix("-s")?;
            let index = match index.as_bytes() {
                [digit @ b'1'..=b'9'] => digit - b'0',
                _ => return None,
            };
            if index > MAX_STEP_INDEX {
                return None;
            }
            (id, Some(index))
        }
        _ => return None,
    };
    let parsed = Uuid::parse_str(id).ok()?;
    (parsed.as_hyphenated().to_string() == id).then_some((parsed, step))
}

/// A spec that cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum SpecError {
    /// The file could not be read.
    #[error("cannot read the launch spec: {0}")]
    Read(#[from] std::io::Error),
    /// The file is larger than [`MAX_SPEC_BYTES`].
    #[error("the launch spec is larger than {MAX_SPEC_BYTES} bytes")]
    TooLarge,
    /// The file is not a valid spec.
    #[error("the launch spec is not valid JSON for this version: {0}")]
    Parse(String),
    /// A field breaks a rule.
    #[error("launch spec field `{field}` is invalid: {reason}")]
    Invalid {
        /// The field.
        field: &'static str,
        /// What is wrong.
        reason: String,
    },
}

fn invalid(field: &'static str, reason: impl Into<String>) -> SpecError {
    SpecError::Invalid {
        field,
        reason: reason.into(),
    }
}

impl LaunchSpec {
    /// Reads and validates the spec at `path`.
    pub fn load(path: &Path) -> Result<Self, SpecError> {
        use std::io::Read;
        let file = std::fs::File::open(path)?;
        let mut bytes = Vec::new();
        file.take(MAX_SPEC_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_SPEC_BYTES {
            return Err(SpecError::TooLarge);
        }
        Self::parse(&bytes)
    }

    /// Parses and validates spec JSON.
    pub fn parse(bytes: &[u8]) -> Result<Self, SpecError> {
        let spec: Self =
            serde_json::from_slice(bytes).map_err(|e| SpecError::Parse(e.to_string()))?;
        spec.validate()?;
        Ok(spec)
    }

    /// Serializes the spec for Woven to write.
    pub fn to_json(&self) -> Result<Vec<u8>, SpecError> {
        self.validate()?;
        serde_json::to_vec_pretty(self).map_err(|e| SpecError::Parse(e.to_string()))
    }

    /// Checks every field against the limits.
    pub fn validate(&self) -> Result<(), SpecError> {
        if self.version != SPEC_VERSION {
            return Err(invalid(
                "version",
                format!("expected {SPEC_VERSION}, found {}", self.version),
            ));
        }
        absolute("program", &self.program)?;
        absolute("cwd", &self.cwd)?;
        absolute("server_dir", &self.server_dir)?;
        if self.args.len() > MAX_ARGS {
            return Err(invalid("args", format!("more than {MAX_ARGS} entries")));
        }
        if self
            .args
            .iter()
            .any(|a| a.len() > MAX_ARG_BYTES || a.contains('\0'))
        {
            return Err(invalid(
                "args",
                format!("an entry is over {MAX_ARG_BYTES} bytes or holds NUL"),
            ));
        }
        if self.env.len() + self.inherit_env.len() > MAX_ENV {
            return Err(invalid("env", format!("more than {MAX_ENV} entries")));
        }
        for (name, value) in &self.env {
            env_name("env", name)?;
            if value.len() > MAX_ENV_VALUE || value.contains('\0') {
                return Err(invalid(
                    "env",
                    format!("value of {name} is over {MAX_ENV_VALUE} bytes or holds NUL"),
                ));
            }
        }
        for name in &self.inherit_env {
            env_name("inherit_env", name)?;
        }
        self.validate_stop()?;
        self.validate_log()?;
        if let Some(step) = &self.step {
            if !(1..=MAX_STEP_INDEX).contains(&step.index) {
                return Err(invalid(
                    "step.index",
                    format!("must be 1 to {MAX_STEP_INDEX}"),
                ));
            }
            if step.channel_id == self.server_id || step.channel_id.is_nil() {
                return Err(invalid("step.channel_id", "must be its own id"));
            }
            let key_ok = !step.key.is_empty()
                && step.key.len() <= 64
                && step
                    .key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
            if !key_ok {
                return Err(invalid("step.key", "not a launch step key"));
            }
        }
        validate_endpoint(&self.ipc_endpoint)
    }

    /// The instance name the shim runs as (`--server`): see [`instance_name`].
    pub fn instance(&self) -> String {
        instance_name(self.server_id, self.step.as_ref().map(|s| s.index))
    }

    /// The id the shim attaches to Woven with and records its exit under: the server id, or
    /// the step's channel id.
    pub fn ipc_id(&self) -> Uuid {
        self.step.as_ref().map_or(self.server_id, |s| s.channel_id)
    }

    fn validate_stop(&self) -> Result<(), SpecError> {
        if !(1..=MAX_GRACEFUL_SECS).contains(&self.stop.graceful_timeout_secs) {
            return Err(invalid(
                "stop.graceful_timeout_secs",
                format!("must be 1 to {MAX_GRACEFUL_SECS}"),
            ));
        }
        match (self.stop.method, self.stop.command.as_deref()) {
            (StopMethod::Stdin, Some(command)) if !command.is_empty() => {
                if !valid_stdin_line(command) {
                    return Err(invalid(
                        "stop.command",
                        "must be one line without NUL, at most 4096 bytes",
                    ));
                }
            }
            (StopMethod::Stdin, _) => {
                return Err(invalid("stop.command", "required for the stdin method"));
            }
            (StopMethod::Signal, Some(_)) => {
                return Err(invalid("stop.command", "only allowed for the stdin method"));
            }
            (StopMethod::Signal, None) => {}
        }
        let StopSpec {
            method,
            before,
            wait_secs,
            ..
        } = &self.stop;
        let sent = *method == StopMethod::Stdin || before.is_empty();
        let good = |line: &String| !line.is_empty() && valid_stdin_line(line);
        if !sent || before.len() > MAX_STOP_BEFORE || !before.iter().all(good) {
            return Err(invalid(
                "stop.before",
                format!("at most {MAX_STOP_BEFORE} lines, only for the stdin method"),
            ));
        }
        if *wait_secs > 0 && (before.is_empty() || *wait_secs >= self.stop.graceful_timeout_secs) {
            return Err(invalid(
                "stop.wait_secs",
                "needs lines to wait after and must be shorter than the graceful timeout",
            ));
        }
        Ok(())
    }

    fn validate_log(&self) -> Result<(), SpecError> {
        if !(64 * 1024..=1024 * 1024 * 1024).contains(&self.log.max_file_bytes) {
            return Err(invalid("log.max_file_bytes", "must be 64 KiB to 1 GiB"));
        }
        if !(1..=10).contains(&self.log.files) {
            return Err(invalid("log.files", "must be 1 to 10"));
        }
        if !(100..=100_000).contains(&self.log.ring_lines) {
            return Err(invalid("log.ring_lines", "must be 100 to 100000"));
        }
        Ok(())
    }

    /// `<server_dir>/.gameweaver`, or `<server_dir>/.gameweaver/s<index>` for a launch step
    /// besides the primary.
    pub fn state_dir(&self) -> PathBuf {
        state_dir(&self.server_dir, self.step.as_ref().map(|s| s.index))
    }
}

/// The directory of the console log and the exit record of a launch in `server_dir`; see
/// [`LaunchSpec::state_dir`].
pub fn state_dir(server_dir: &Path, step: Option<u8>) -> PathBuf {
    let dir = server_dir.join(STATE_DIR);
    match step {
        None => dir,
        Some(index) => dir.join(format!("s{index}")),
    }
}

fn absolute(field: &'static str, path: &Path) -> Result<(), SpecError> {
    let text = path.to_string_lossy();
    if !path.is_absolute()
        || text.contains('\0')
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(invalid(field, "must be an absolute path without `..`"));
    }
    Ok(())
}

fn env_name(field: &'static str, name: &str) -> Result<(), SpecError> {
    let mut chars = name.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    if !first_ok
        || name.len() > MAX_ENV_NAME
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(invalid(
            field,
            format!("`{name}` is not a variable name ([A-Za-z_][A-Za-z0-9_]*)"),
        ));
    }
    Ok(())
}

/// Checks an IPC endpoint for the current OS: an absolute socket path on Unix, a local
/// `\\.\pipe\` name on Windows.
pub fn validate_endpoint(endpoint: &str) -> Result<(), SpecError> {
    if endpoint.is_empty() || endpoint.len() > MAX_ENDPOINT || endpoint.contains('\0') {
        return Err(invalid("ipc_endpoint", "empty, too long or holds NUL"));
    }
    if cfg!(windows) {
        let name = endpoint.strip_prefix(r"\\.\pipe\").unwrap_or("");
        if name.is_empty() || name.contains(['/', '\\']) {
            return Err(invalid("ipc_endpoint", r"must be \\.\pipe\<name>"));
        }
    } else if !Path::new(endpoint).is_absolute() || endpoint.contains("/../") {
        return Err(invalid("ipc_endpoint", "must be an absolute socket path"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(r"C:\srv")
        } else {
            PathBuf::from("/srv")
        }
    }

    fn endpoint() -> String {
        if cfg!(windows) {
            r"\\.\pipe\gameweaver-woven-runtime".to_owned()
        } else {
            "/run/gameweaver-woven/runtime.sock".to_owned()
        }
    }

    fn spec() -> LaunchSpec {
        LaunchSpec {
            version: SPEC_VERSION,
            server_id: Uuid::new_v4(),
            launch_id: Uuid::new_v4(),
            program: root().join("game").join("server"),
            args: vec!["-port".to_owned(), "27015".to_owned()],
            cwd: root().join("game"),
            server_dir: root().join("game"),
            env: BTreeMap::from([("LANG".to_owned(), "C.UTF-8".to_owned())]),
            inherit_env: vec!["SystemRoot".to_owned()],
            stop: StopSpec {
                before: Vec::new(),
                wait_secs: 0,
                method: StopMethod::Stdin,
                command: Some("stop".to_owned()),
                signal: StopSignal::Sigterm,
                graceful_timeout_secs: 30,
            },
            log: LogLimits::default(),
            ipc_endpoint: endpoint(),
            step: None,
        }
    }

    #[test]
    fn a_valid_spec_round_trips() {
        let spec = spec();
        let parsed = LaunchSpec::parse(&spec.to_json().unwrap()).unwrap();
        assert_eq!(parsed, spec);
        assert_eq!(parsed.log.ring_lines, 5000);
        assert_eq!(parsed.log.max_file_bytes, 10 * 1024 * 1024);
        assert_eq!(parsed.log.files, 3);
    }

    #[test]
    fn a_step_spec_names_its_instance_state_dir_and_channel() {
        let mut spec = spec();
        let plain = String::from_utf8(spec.to_json().unwrap()).unwrap();
        assert!(
            !plain.contains("\"step\""),
            "a primary spec has no step field"
        );
        assert_eq!(spec.instance(), spec.server_id.to_string());
        assert_eq!(spec.ipc_id(), spec.server_id);
        assert_eq!(spec.state_dir(), root().join("game").join(STATE_DIR));

        let channel = Uuid::new_v4();
        spec.step = Some(SpecStep {
            index: 2,
            key: "db.proxy-1".to_owned(),
            channel_id: channel,
        });
        let parsed = LaunchSpec::parse(&spec.to_json().unwrap()).unwrap();
        assert_eq!(parsed, spec);
        assert_eq!(spec.instance(), format!("{}-s2", spec.server_id));
        assert_eq!(spec.ipc_id(), channel);
        assert_eq!(
            spec.state_dir(),
            root().join("game").join(STATE_DIR).join("s2")
        );
        assert_eq!(
            parse_instance(&spec.instance()),
            Some((spec.server_id, Some(2)))
        );

        for bad in [0, 4, 9] {
            spec.step = Some(SpecStep {
                index: bad,
                key: "db".to_owned(),
                channel_id: channel,
            });
            assert!(spec.validate().is_err(), "index {bad}");
        }
        for bad in ["", "../x", "a b", "a/b"] {
            spec.step = Some(SpecStep {
                index: 1,
                key: bad.to_owned(),
                channel_id: channel,
            });
            assert!(spec.validate().is_err(), "key {bad:?}");
        }
        let server = spec.server_id;
        spec.step = Some(SpecStep {
            index: 1,
            key: "db".to_owned(),
            channel_id: server,
        });
        assert!(spec.validate().is_err());
    }

    #[test]
    fn instance_names_accept_only_the_two_exact_shapes() {
        let id = Uuid::new_v4();
        let lower = id.as_hyphenated().to_string();
        assert_eq!(parse_instance(&lower), Some((id, None)));
        for index in 1..=3 {
            assert_eq!(
                parse_instance(&format!("{lower}-s{index}")),
                Some((id, Some(index)))
            );
        }
        let upper = lower.to_uppercase();
        for bad in [
            format!("{lower}-s0"),
            format!("{lower}-s4"),
            format!("{lower}-s10"),
            format!("{lower}-s1x"),
            format!("{lower}-S1"),
            format!("{lower}s1"),
            format!("{lower}-s"),
            format!("{lower}-s1-s1"),
            format!("{upper}-s1"),
            upper,
            id.simple().to_string(),
            format!("{{{lower}}}"),
            format!("../{lower}"),
            String::new(),
        ] {
            assert_eq!(parse_instance(&bad), None, "{bad}");
        }
    }

    type Change = Box<dyn Fn(&mut LaunchSpec)>;

    #[test]
    fn rejects_bad_fields() {
        let cases: Vec<(&str, Change)> = vec![
            ("version", Box::new(|s| s.version = 2)),
            ("program", Box::new(|s| s.program = PathBuf::from("server"))),
            ("cwd", Box::new(|s| s.cwd = root().join("..").join("etc"))),
            ("args", Box::new(|s| s.args.push("a\0b".to_owned()))),
            (
                "env",
                Box::new(|s| {
                    s.env.insert("BAD=NAME".to_owned(), "x".to_owned());
                }),
            ),
            (
                "env",
                Box::new(|s| {
                    s.env.insert("1ST".to_owned(), "x".to_owned());
                }),
            ),
            (
                "inherit_env",
                Box::new(|s| s.inherit_env.push(String::new())),
            ),
            (
                "stop.command",
                Box::new(|s| s.stop.command = Some("a\nb".to_owned())),
            ),
            ("stop.command", Box::new(|s| s.stop.command = None)),
            (
                "stop.before",
                Box::new(|s| s.stop.before = vec!["save".to_owned(); MAX_STOP_BEFORE + 1]),
            ),
            (
                "stop.before",
                Box::new(|s| s.stop.before = vec!["a\nb".to_owned()]),
            ),
            ("stop.wait_secs", Box::new(|s| s.stop.wait_secs = 1)),
            (
                "stop.wait_secs",
                Box::new(|s| {
                    s.stop.before = vec!["save".to_owned()];
                    s.stop.wait_secs = s.stop.graceful_timeout_secs;
                }),
            ),
            (
                "stop.command",
                Box::new(|s| s.stop.method = StopMethod::Signal),
            ),
            (
                "stop.graceful_timeout_secs",
                Box::new(|s| s.stop.graceful_timeout_secs = 0),
            ),
            ("log.files", Box::new(|s| s.log.files = 0)),
            (
                "log.max_file_bytes",
                Box::new(|s| s.log.max_file_bytes = 10),
            ),
            ("log.ring_lines", Box::new(|s| s.log.ring_lines = 1_000_000)),
            (
                "ipc_endpoint",
                Box::new(|s| s.ipc_endpoint = "relative".to_owned()),
            ),
        ];
        for (field, change) in cases {
            let mut spec = spec();
            change(&mut spec);
            match spec.validate() {
                Err(SpecError::Invalid { field: got, .. }) => assert_eq!(got, field),
                other => panic!("{field}: expected invalid, got {other:?}"),
            }
        }
    }

    #[test]
    fn unknown_fields_and_oversized_files_are_refused() {
        let mut value = serde_json::to_value(spec()).unwrap();
        value["shell"] = serde_json::Value::Bool(true);
        let bytes = serde_json::to_vec(&value).unwrap();
        assert!(matches!(
            LaunchSpec::parse(&bytes),
            Err(SpecError::Parse(_))
        ));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("launch.json");
        let huge = vec![b' '; usize::try_from(MAX_SPEC_BYTES).unwrap() + 1];
        std::fs::write(&path, huge).unwrap();
        assert!(matches!(LaunchSpec::load(&path), Err(SpecError::TooLarge)));
    }
}
