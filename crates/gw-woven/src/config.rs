//! Woven configuration, read from a TOML file once at start-up. Woven never writes it; enrollment
//! writes credentials to the state dir.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::paths::{WovenPaths, require_absolute};

const DEFAULT_HEARTBEAT_SECS: u64 = 15;
const HEARTBEAT_RANGE: std::ops::RangeInclusive<u64> = 5..=60;
const DEFAULT_MAX_PARALLEL_COMMANDS: u32 = 4;
const MAX_PARALLEL_COMMANDS_RANGE: std::ops::RangeInclusive<u32> = 1..=64;

/// Failure to load or validate the configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file could not be read.
    #[error("cannot read config file {}: {source}", path.display())]
    Read {
        /// The config file.
        path: PathBuf,
        /// The underlying I/O error.
        source: std::io::Error,
    },
    /// The file is not valid TOML.
    #[error("invalid TOML in {}: {message}", path.display())]
    Syntax {
        /// The config file.
        path: PathBuf,
        /// The parser message, including the line.
        message: String,
    },
    /// A key is unknown, mistyped or out of range; the message names the key.
    #[error("invalid configuration: {0}")]
    Invalid(String),
}

/// Where the loaded configuration came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigSource {
    /// Read from this file.
    File(PathBuf),
    /// The default file does not exist; built-in defaults apply.
    Defaults(PathBuf),
}

/// The validated Woven configuration.
#[derive(Debug, Clone)]
pub struct WovenConfig {
    /// Server URL (`https://host:port`); set by the installer or by enrollment.
    pub server_url: Option<String>,
    /// SHA-256 fingerprint of the server CA, lowercase hex without separators.
    pub ca_sha256: Option<String>,
    /// Seconds between heartbeats.
    pub heartbeat_secs: u64,
    /// Filesystem roots for game servers and backups.
    pub paths: PathsConfig,
    /// Concurrency limits.
    pub limits: LimitsConfig,
    /// Logging.
    pub log: LogConfig,
    /// Game process isolation.
    pub runtime: RuntimeConfig,
    /// `SteamCMD` installs.
    pub steamcmd: SteamCmdConfig,
    /// The file the configuration was read from, if any.
    pub source: ConfigSource,
}

/// `[paths]` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathsConfig {
    /// Parent of every game server directory.
    pub servers_root: PathBuf,
    /// Backup archives.
    pub backups_root: PathBuf,
}

/// `[limits]` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitsConfig {
    /// Commands from the server that may run at the same time.
    pub max_parallel_commands: u32,
}

/// `[runtime]` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeConfig {
    /// How game processes are isolated; `none` runs them as Woven's account and is shown as a
    /// warning on the host page.
    pub isolation: crate::runtime::isolation::IsolationMode,
    /// Absolute paths of the interpreters game definitions may name
    /// (`[runtime.interpreters]`); a missing one fails the start of a game that needs it.
    pub interpreters: crate::runtime::launch::Interpreters,
}

/// `[steamcmd]` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamCmdConfig {
    /// Free disk space, in GiB, a Steam install needs when its game has no size estimate.
    pub min_free_gb: u64,
}

/// `[log]` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogConfig {
    /// `tracing` filter directive, for example `info` or `gw_woven=debug`.
    pub level: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FileConfig {
    server_url: Option<String>,
    ca_sha256: Option<String>,
    heartbeat_secs: Option<u64>,
    paths: FilePaths,
    limits: FileLimits,
    log: FileLog,
    runtime: FileRuntime,
    steamcmd: FileSteamCmd,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FileSteamCmd {
    min_free_gb: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FileRuntime {
    isolation: Option<crate::runtime::isolation::IsolationMode>,
    interpreters: FileInterpreters,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FileInterpreters {
    java: Option<PathBuf>,
    dotnet: Option<PathBuf>,
    powershell: Option<PathBuf>,
    bash: Option<PathBuf>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FilePaths {
    servers_root: Option<PathBuf>,
    backups_root: Option<PathBuf>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FileLimits {
    max_parallel_commands: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FileLog {
    level: Option<String>,
}

impl WovenConfig {
    /// Load the config file named in `paths`. A missing file is an error when `explicit` is set,
    /// otherwise the built-in defaults apply.
    pub fn load(paths: &WovenPaths, explicit: bool) -> Result<Self, ConfigError> {
        let path = &paths.config_file;
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text, path, paths),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && !explicit => {
                Self::from_file(
                    FileConfig::default(),
                    ConfigSource::Defaults(path.clone()),
                    paths,
                )
            }
            Err(source) => Err(ConfigError::Read {
                path: path.clone(),
                source,
            }),
        }
    }

    /// Parse and validate `text` as the contents of `path`.
    pub fn parse(text: &str, path: &Path, paths: &WovenPaths) -> Result<Self, ConfigError> {
        let value = toml::from_str::<toml::Table>(text).map_err(|e| ConfigError::Syntax {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;
        let file: FileConfig = serde_path_to_error::deserialize(toml::Value::Table(value))
            .map_err(|e| ConfigError::Invalid(format!("{}: {}", e.path(), e.inner())))?;
        Self::from_file(file, ConfigSource::File(path.to_path_buf()), paths)
    }

    fn from_file(
        file: FileConfig,
        source: ConfigSource,
        paths: &WovenPaths,
    ) -> Result<Self, ConfigError> {
        let server_url = file
            .server_url
            .map(|url| validate_server_url(&url).map(|()| url))
            .transpose()
            .map_err(|e| ConfigError::Invalid(format!("server_url: {e}")))?;
        let ca_sha256 = file
            .ca_sha256
            .map(|fp| normalize_fingerprint(&fp))
            .transpose()
            .map_err(|e| ConfigError::Invalid(format!("ca_sha256: {e}")))?;
        let heartbeat_secs = file.heartbeat_secs.unwrap_or(DEFAULT_HEARTBEAT_SECS);
        if !HEARTBEAT_RANGE.contains(&heartbeat_secs) {
            return Err(ConfigError::Invalid(format!(
                "heartbeat_secs: must be between {} and {}",
                HEARTBEAT_RANGE.start(),
                HEARTBEAT_RANGE.end()
            )));
        }
        let servers_root = file
            .paths
            .servers_root
            .unwrap_or_else(|| paths.default_servers_root.clone());
        let backups_root = file
            .paths
            .backups_root
            .unwrap_or_else(|| paths.default_backups_root.clone());
        for (key, path) in [
            ("paths.servers_root", &servers_root),
            ("paths.backups_root", &backups_root),
        ] {
            require_absolute(path, key).map_err(|e| ConfigError::Invalid(e.to_string()))?;
        }
        if servers_root.starts_with(&backups_root) || backups_root.starts_with(&servers_root) {
            return Err(ConfigError::Invalid(
                "paths: servers_root and backups_root must not contain each other; game processes can write servers_root".to_owned(),
            ));
        }
        let max_parallel_commands = file
            .limits
            .max_parallel_commands
            .unwrap_or(DEFAULT_MAX_PARALLEL_COMMANDS);
        if !MAX_PARALLEL_COMMANDS_RANGE.contains(&max_parallel_commands) {
            return Err(ConfigError::Invalid(format!(
                "limits.max_parallel_commands: must be between {} and {}",
                MAX_PARALLEL_COMMANDS_RANGE.start(),
                MAX_PARALLEL_COMMANDS_RANGE.end()
            )));
        }
        let defaults = crate::runtime::launch::Interpreters::platform_default();
        let interpreters = crate::runtime::launch::Interpreters {
            java: file.runtime.interpreters.java.or(defaults.java),
            dotnet: file.runtime.interpreters.dotnet.or(defaults.dotnet),
            powershell: file.runtime.interpreters.powershell.or(defaults.powershell),
            bash: file.runtime.interpreters.bash.or(defaults.bash),
        };
        interpreters.validate().map_err(ConfigError::Invalid)?;
        let min_free_gb = file
            .steamcmd
            .min_free_gb
            .unwrap_or(crate::steamcmd::DEFAULT_MIN_FREE_GB);
        if min_free_gb > 100_000 {
            return Err(ConfigError::Invalid(
                "steamcmd.min_free_gb: must be at most 100000".to_owned(),
            ));
        }
        let level = file.log.level.unwrap_or_else(|| "info".to_owned());
        if tracing_subscriber::EnvFilter::try_new(&level).is_err() {
            return Err(ConfigError::Invalid(
                "log.level: not a valid filter directive".to_owned(),
            ));
        }
        Ok(Self {
            server_url,
            ca_sha256,
            heartbeat_secs,
            paths: PathsConfig {
                servers_root,
                backups_root,
            },
            limits: LimitsConfig {
                max_parallel_commands,
            },
            log: LogConfig { level },
            runtime: RuntimeConfig {
                isolation: file.runtime.isolation.unwrap_or_default(),
                interpreters,
            },
            steamcmd: SteamCmdConfig { min_free_gb },
            source,
        })
    }
}

/// Accept `https://` and `wss://` URLs with a host, without credentials, query or fragment, so
/// the URL is safe to print and log.
pub fn validate_server_url(url: &str) -> Result<(), &'static str> {
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("must not contain whitespace or control characters");
    }
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("wss://"))
        .ok_or("must start with https:// or wss://")?;
    if rest.contains(['?', '#']) {
        return Err("must not contain a query or fragment");
    }
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.contains('@') {
        return Err("must not contain credentials");
    }
    if authority.is_empty() || authority.starts_with(':') {
        return Err("must name a host");
    }
    Ok(())
}

/// Lowercase 64-hex SHA-256 fingerprint; `:` separators are accepted and removed.
pub fn normalize_fingerprint(raw: &str) -> Result<String, &'static str> {
    let hex: String = raw.chars().filter(|c| *c != ':').collect();
    if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("must be a SHA-256 fingerprint: 64 hex characters");
    }
    Ok(hex.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn test_paths() -> WovenPaths {
        let base = std::env::temp_dir().join("gw-woven-config-test");
        WovenPaths {
            config_file: base.join("woven.toml"),
            state_dir: base.join("state"),
            log_dir: None,
            default_servers_root: base.join("servers"),
            default_backups_root: base.join("backups"),
        }
    }

    fn parse(text: &str) -> Result<WovenConfig, ConfigError> {
        let paths = test_paths();
        WovenConfig::parse(text, &paths.config_file, &paths)
    }

    #[test]
    fn empty_file_uses_defaults() {
        let config = parse("").unwrap();
        assert_eq!(config.heartbeat_secs, 15);
        assert_eq!(config.limits.max_parallel_commands, 4);
        assert_eq!(config.log.level, "info");
        assert_eq!(config.paths.servers_root, test_paths().default_servers_root);
        assert!(config.server_url.is_none());
    }

    #[test]
    fn missing_default_file_uses_defaults_but_explicit_file_must_exist() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = test_paths();
        paths.config_file = dir.path().join("absent.toml");
        let config = WovenConfig::load(&paths, false).unwrap();
        assert_eq!(
            config.source,
            ConfigSource::Defaults(paths.config_file.clone())
        );
        assert!(matches!(
            WovenConfig::load(&paths, true),
            Err(ConfigError::Read { .. })
        ));
    }

    #[test]
    fn full_file_is_read() {
        let servers = test_paths().state_dir.join("srv");
        let backups = test_paths().state_dir.join("bak");
        let text = format!(
            "server_url = \"https://gw.example.test:7443\"\n\
             ca_sha256 = \"{}\"\n\
             heartbeat_secs = 30\n\
             [paths]\nservers_root = {:?}\nbackups_root = {:?}\n\
             [limits]\nmax_parallel_commands = 8\n\
             [log]\nlevel = \"gw_woven=debug\"\n",
            "AB:".repeat(31) + "AB",
            servers,
            backups,
        );
        let config = parse(&text).unwrap();
        assert_eq!(
            config.server_url.as_deref(),
            Some("https://gw.example.test:7443")
        );
        assert_eq!(config.ca_sha256.unwrap(), "ab".repeat(32));
        assert_eq!(config.heartbeat_secs, 30);
        assert_eq!(config.paths.servers_root, servers);
        assert_eq!(config.limits.max_parallel_commands, 8);
        assert_eq!(config.log.level, "gw_woven=debug");
    }

    #[test]
    fn unknown_keys_are_rejected_with_their_path() {
        let err = parse("[limits]\nbogus = 1\n").unwrap_err().to_string();
        assert!(err.contains("limits") && err.contains("bogus"), "{err}");
    }

    #[test]
    fn invalid_values_are_rejected() {
        for (text, key) in [
            ("server_url = \"http://plain.example.test\"", "server_url"),
            (
                "server_url = \"https://user:pw@gw.example.test\"",
                "server_url",
            ),
            (
                "server_url = \"https://gw.example.test/?t=1\"",
                "server_url",
            ),
            ("server_url = \"https://\"", "server_url"),
            ("ca_sha256 = \"abc\"", "ca_sha256"),
            ("heartbeat_secs = 1", "heartbeat_secs"),
            (
                "[limits]\nmax_parallel_commands = 0",
                "max_parallel_commands",
            ),
            ("[log]\nlevel = \"[[[\"", "log.level"),
            (
                "[paths]\nservers_root = \"relative/dir\"",
                "paths.servers_root",
            ),
        ] {
            let err = parse(text).unwrap_err().to_string();
            assert!(err.contains(key), "{text}: {err}");
        }
    }

    #[test]
    fn isolation_is_dedicated_unless_explicitly_off() {
        use crate::runtime::isolation::IsolationMode;
        assert_eq!(
            parse("").unwrap().runtime.isolation,
            IsolationMode::Dedicated
        );
        assert_eq!(
            parse("[runtime]\nisolation = \"none\"")
                .unwrap()
                .runtime
                .isolation,
            IsolationMode::None
        );
        let err = parse("[runtime]\nisolation = \"off\"")
            .unwrap_err()
            .to_string();
        assert!(err.contains("runtime.isolation"), "{err}");
    }

    #[test]
    fn interpreters_must_be_absolute() {
        let absolute = if cfg!(windows) {
            r"C:\Java\bin\java.exe"
        } else {
            "/opt/java/bin/java"
        };
        let config = parse(&format!("[runtime.interpreters]\njava = '{absolute}'")).unwrap();
        assert_eq!(
            config.runtime.interpreters.java.as_deref(),
            Some(std::path::Path::new(absolute))
        );
        let err = parse("[runtime.interpreters]\njava = \"java\"")
            .unwrap_err()
            .to_string();
        assert!(err.contains("runtime.interpreters.java"), "{err}");
        let err = parse("[runtime.interpreters]\npython = \"/usr/bin/python3\"")
            .unwrap_err()
            .to_string();
        assert!(err.contains("python"), "{err}");
    }

    #[test]
    fn nested_roots_are_rejected() {
        let root = test_paths().state_dir;
        let text = format!(
            "[paths]\nservers_root = {:?}\nbackups_root = {:?}\n",
            root,
            root.join("backups")
        );
        assert!(
            parse(&text)
                .unwrap_err()
                .to_string()
                .contains("contain each other")
        );
    }

    #[test]
    fn steamcmd_free_space_defaults_and_is_bounded() {
        assert_eq!(parse("").unwrap().steamcmd.min_free_gb, 20);
        assert_eq!(
            parse("[steamcmd]\nmin_free_gb = 5\n")
                .unwrap()
                .steamcmd
                .min_free_gb,
            5
        );
        assert!(parse("[steamcmd]\nmin_free_gb = 100001\n").is_err());
        assert!(parse("[steamcmd]\nunknown = 1\n").is_err());
    }
}
