//! Layered server configuration: defaults, then a TOML file, then `GW__SECTION__KEY` environment
//! variables. Keys ending in `_file` name a file the secret is read from.

pub mod secrets;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::client_ip::IpNet;
use secrets::{SecretError, read_secret_file};

const ENV_PREFIX: &str = "GW__";

/// Failure to load or validate the configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The config file could not be read.
    #[error("cannot read config file {}: {source}", path.display())]
    Read {
        /// The config file.
        path: PathBuf,
        /// The underlying I/O error.
        source: std::io::Error,
    },
    /// The config file is not valid TOML.
    #[error("invalid TOML in {}: {message}", path.display())]
    Syntax {
        /// The config file.
        path: PathBuf,
        /// The parser message, including the line.
        message: String,
    },
    /// A key is unknown, mistyped or out of range; the message is qualified with the key path.
    #[error("invalid configuration: {0}")]
    Invalid(String),
    /// An environment variable does not map to a config key.
    #[error("invalid environment variable {0}: expected GW__SECTION__KEY")]
    BadEnvName(String),
    /// A `_file` secret could not be loaded.
    #[error(transparent)]
    Secret(#[from] SecretError),
}

/// Root of the server configuration.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ServerConfig {
    /// Browser and API listener.
    pub http: HttpConfig,
    /// Listener Woven hosts connect to.
    pub woven: WovenConfig,
    /// Database connection.
    pub database: DatabaseConfig,
    /// Key material and session settings.
    pub security: SecurityConfig,
    /// Audit trail retention.
    pub audit: AuditConfig,
    /// Logging output.
    pub log: LogConfig,
    /// Filesystem locations.
    pub paths: PathsConfig,
    /// Background job scheduling.
    pub jobs: JobsConfig,
    /// API documentation.
    pub api: ApiConfig,
    /// Self-update locations that must never be runtime settings.
    pub updates: UpdatesConfig,
}

/// `[http]` section.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HttpConfig {
    /// Address the HTTP listener binds to.
    pub bind: SocketAddr,
    /// External URL users reach the server at, for links and cookies.
    pub public_url: Option<String>,
    /// Peers (addresses or CIDR ranges) whose forwarded headers are trusted.
    pub trusted_proxies: Vec<IpNet>,
    /// Maximum accepted request body size.
    pub body_limit_bytes: usize,
    /// Per-request timeout.
    pub request_timeout_secs: u64,
    /// Send the Content-Security-Policy as report-only while rolling out a change.
    pub csp_report_only: bool,
    /// Serve the web UI from this directory instead of the embedded build.
    pub web_dir: Option<PathBuf>,
    /// Terminate TLS for browsers in the server; plain HTTP when unset.
    pub tls: Option<TlsConfig>,
}

impl HttpConfig {
    /// Where a process on this machine reaches the listener: `bind`, with loopback in place of
    /// an unspecified address.
    pub fn local_addr(&self) -> SocketAddr {
        let ip = match self.bind.ip() {
            IpAddr::V4(ip) if ip.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
            IpAddr::V6(ip) if ip.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
            ip => ip,
        };
        SocketAddr::new(ip, self.bind.port())
    }
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([127, 0, 0, 1], 7080)),
            public_url: None,
            trusted_proxies: Vec::new(),
            body_limit_bytes: 2 * 1024 * 1024,
            request_timeout_secs: 30,
            csp_report_only: false,
            web_dir: None,
            tls: None,
        }
    }
}

/// `[http.tls]` section. Both files are set, or neither to use a generated self-signed
/// certificate stored in the data directory.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct TlsConfig {
    /// PEM certificate chain.
    pub cert_file: Option<PathBuf>,
    /// PEM private key.
    pub key_file: Option<PathBuf>,
}

/// `[woven]` section.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct WovenConfig {
    /// Address the Woven listener binds to.
    pub bind: SocketAddr,
    /// Hostname or address Woven hosts use to reach this server.
    pub public_host: Option<String>,
}

impl Default for WovenConfig {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([0, 0, 0, 0], 7443)),
            public_host: None,
        }
    }
}

/// `[database]` section.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DatabaseConfig {
    /// Connection URL; defaults to a SQLite file in the data directory.
    pub url: Option<String>,
    /// File holding the connection URL, for URLs that embed a password.
    pub url_file: Option<PathBuf>,
    /// Maximum pooled connections.
    pub max_connections: u32,
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            url: None,
            url_file: None,
            max_connections: 10,
        }
    }
}

/// `[security]` section.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SecurityConfig {
    /// File holding the key-encryption key for secrets at rest.
    pub kek_file: Option<PathBuf>,
    /// Idle session lifetime in minutes.
    pub session_idle_minutes: u32,
    /// Maximum session lifetime in hours.
    pub session_absolute_hours: u32,
    /// Mark session cookies `Secure` when `http.public_url` is unset; otherwise the scheme of
    /// `public_url` decides.
    pub cookie_secure: bool,
    /// Argon2id memory cost in KiB; at least 19456 (19 MiB).
    pub password_memory_kib: u32,
    /// Argon2id passes; at least 2.
    pub password_iterations: u32,
    /// Argon2id lanes.
    pub password_parallelism: u32,
    /// Password hashes computed at once; each holds `password_memory_kib` while it runs.
    pub password_hash_concurrency: usize,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            kek_file: None,
            session_idle_minutes: 30,
            session_absolute_hours: 168,
            cookie_secure: true,
            password_memory_kib: 64 * 1024,
            password_iterations: 3,
            password_parallelism: 1,
            password_hash_concurrency: 2,
        }
    }
}

/// `[audit]` section.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AuditConfig {
    /// Days audit events are kept; `0` keeps them forever.
    pub retention_days: u32,
}

impl Default for AuditConfig {
    fn default() -> Self {
        Self {
            retention_days: crate::audit::retention::DEFAULT_RETENTION_DAYS,
        }
    }
}

/// Log output format.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    /// Human-readable lines.
    #[default]
    Text,
    /// One JSON object per line.
    Json,
}

/// `[log]` section.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LogConfig {
    /// `tracing` filter directive, for example `info` or `gw_server=debug`.
    pub level: String,
    /// Output format.
    pub format: LogFormat,
    /// Directory for daily-rotated log files; logs go to stderr when unset.
    pub dir: Option<PathBuf>,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            level: "info".into(),
            format: LogFormat::Text,
            dir: None,
        }
    }
}

/// `[paths]` section.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PathsConfig {
    /// Directory for the database, backups and other server state.
    pub data_dir: PathBuf,
}

impl Default for PathsConfig {
    fn default() -> Self {
        Self {
            data_dir: default_data_dir(),
        }
    }
}

/// `[jobs]` section.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct JobsConfig {
    /// Time of day (24-hour `HH:MM`) at which daily jobs run, in `timezone`.
    pub daily_time: String,
    /// IANA time zone name for `daily_time` and for operator-set daily and cron schedules.
    pub timezone: String,
}

impl Default for JobsConfig {
    fn default() -> Self {
        Self {
            daily_time: "04:00".into(),
            timezone: "UTC".into(),
        }
    }
}

/// `[api]` section.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ApiConfig {
    /// Serve `/api/openapi.json` to anonymous callers; signed-in callers only when `false`.
    pub public_spec: bool,
}

/// `[updates]` section: self-update values an administrator sets on the host, never through
/// the web UI, because they decide which programs the server runs.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct UpdatesConfig {
    /// Absolute directory holding `pg_dump` and `pg_restore` for PostgreSQL snapshots. The
    /// tools there are used only when they are owned by root or Administrators and not
    /// writable by the service account. Unset: only such directories on `PATH` are searched.
    pub pg_bin_dir: Option<PathBuf>,
    /// Absolute directory of the signed Woven bundle, replacing the location of the install
    /// kind; for development runs and tests. Never a runtime setting.
    pub woven_bundle_dir: Option<PathBuf>,
}

impl ServerConfig {
    /// Load the config from `path` (when given), overlay the process environment, then validate.
    pub fn load(path: Option<&Path>) -> Result<Self, ConfigError> {
        Self::load_with_env(path, std::env::vars())
    }

    /// Like [`ServerConfig::load`] with an explicit environment, for tests.
    pub fn load_with_env(
        path: Option<&Path>,
        env: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Self, ConfigError> {
        let mut table = match path {
            Some(path) => {
                let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
                    path: path.to_path_buf(),
                    source,
                })?;
                toml::from_str::<toml::Table>(&text).map_err(|e| ConfigError::Syntax {
                    path: path.to_path_buf(),
                    message: e.to_string(),
                })?
            }
            None => toml::Table::new(),
        };
        overlay_env(&mut table, env)?;
        let mut config: Self = serde_path_to_error::deserialize(toml::Value::Table(table))
            .map_err(|e| ConfigError::Invalid(format!("{}: {}", e.path(), e.inner())))?;
        config.resolve_secret_files()?;
        config.validate()?;
        Ok(config)
    }

    /// Database URL, defaulting to a SQLite file in the data directory.
    pub fn database_url(&self) -> String {
        self.database.url.clone().unwrap_or_else(|| {
            let file = self.paths.data_dir.join("gameweaver.db");
            format!("sqlite://{}", file.to_string_lossy().replace('\\', "/"))
        })
    }

    fn resolve_secret_files(&mut self) -> Result<(), ConfigError> {
        if let Some(file) = &self.database.url_file {
            if self.database.url.is_some() {
                return Err(ConfigError::Invalid(
                    "database: set either url or url_file, not both".into(),
                ));
            }
            self.database.url = Some(read_secret_file(file)?.expose().to_owned());
        }
        Ok(())
    }

    fn validate(&self) -> Result<(), ConfigError> {
        let bad = |msg: &str| Err(ConfigError::Invalid(msg.to_owned()));
        if self.http.body_limit_bytes == 0 {
            return bad("http.body_limit_bytes: must be greater than 0");
        }
        if self.http.request_timeout_secs == 0 {
            return bad("http.request_timeout_secs: must be greater than 0");
        }
        if let Some(url) = &self.http.public_url
            && !(url.starts_with("http://") || url.starts_with("https://"))
        {
            return bad("http.public_url: must start with http:// or https://");
        }
        if let Some(tls) = &self.http.tls
            && tls.cert_file.is_some() != tls.key_file.is_some()
        {
            return bad("http.tls: set both cert_file and key_file, or neither");
        }
        if self.woven.public_host.as_deref().is_some_and(str::is_empty) {
            return bad("woven.public_host: must not be empty");
        }
        if self.database.max_connections == 0 {
            return bad("database.max_connections: must be greater than 0");
        }
        if self.security.session_idle_minutes == 0 || self.security.session_absolute_hours == 0 {
            return bad("security: session lifetimes must be greater than 0");
        }
        let params = crate::auth::password::PasswordParams {
            memory_kib: self.security.password_memory_kib,
            iterations: self.security.password_iterations,
            parallelism: self.security.password_parallelism,
        };
        if let Err(message) = params.validate() {
            return Err(ConfigError::Invalid(format!("security.{message}")));
        }
        if self.audit.retention_days > 36_500 {
            return bad("audit.retention_days: must be at most 36500 (0 keeps events forever)");
        }
        if !(1..=64).contains(&self.security.password_hash_concurrency) {
            return bad("security.password_hash_concurrency: must be between 1 and 64");
        }
        if let Err(error) = crate::jobs::schedule::parse_daily_time(&self.jobs.daily_time) {
            return Err(ConfigError::Invalid(format!("jobs.daily_time: {error}")));
        }
        if let Err(error) = crate::jobs::schedule::parse_timezone(&self.jobs.timezone) {
            return Err(ConfigError::Invalid(format!("jobs.timezone: {error}")));
        }
        if tracing_subscriber::EnvFilter::try_new(&self.log.level).is_err() {
            return bad("log.level: not a valid filter directive");
        }
        if self
            .updates
            .pg_bin_dir
            .as_deref()
            .is_some_and(|dir| !dir.is_absolute())
        {
            return bad("updates.pg_bin_dir: must be an absolute path");
        }
        if self
            .updates
            .woven_bundle_dir
            .as_deref()
            .is_some_and(|dir| !dir.is_absolute())
        {
            return bad("updates.woven_bundle_dir: must be an absolute path");
        }
        Ok(())
    }

    /// Warnings about risky but valid settings, logged once at startup.
    pub fn startup_warnings(&self) -> Vec<String> {
        let mut out = Vec::new();
        let plain = self.http.tls.is_none()
            && self
                .http
                .public_url
                .as_deref()
                .is_none_or(|u| u.starts_with("http://"));
        if !self.http.bind.ip().is_loopback() && plain {
            out.push(format!(
                "HTTP listener {} is not loopback and serves plain HTTP; put a TLS terminating proxy in front",
                self.http.bind
            ));
        }
        out
    }
}

fn overlay_env(
    table: &mut toml::Table,
    env: impl IntoIterator<Item = (String, String)>,
) -> Result<(), ConfigError> {
    for (name, value) in env {
        let Some(rest) = name.strip_prefix(ENV_PREFIX) else {
            continue;
        };
        let parts: Vec<String> = rest.split("__").map(str::to_ascii_lowercase).collect();
        let [section, key] = parts.as_slice() else {
            return Err(ConfigError::BadEnvName(name));
        };
        if section.is_empty() || key.is_empty() {
            return Err(ConfigError::BadEnvName(name));
        }
        let entry = table
            .entry(section.clone())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        let toml::Value::Table(section_table) = entry else {
            return Err(ConfigError::Invalid(format!("{section}: expected a table")));
        };
        section_table.insert(key.clone(), coerce_env_value(&value));
    }
    Ok(())
}

/// Interpret a value as a TOML scalar or array when it parses as one, otherwise as a string.
fn coerce_env_value(raw: &str) -> toml::Value {
    toml::from_str::<toml::Table>(&format!("v = {raw}"))
        .ok()
        .and_then(|mut t| t.remove("v"))
        .unwrap_or_else(|| toml::Value::String(raw.to_owned()))
}

/// Config file location when `--config` is not given: `GW_CONFIG`, then Docker's `/config`, then
/// the platform default.
pub fn default_config_path() -> PathBuf {
    if let Some(path) = std::env::var_os("GW_CONFIG") {
        return PathBuf::from(path);
    }
    if running_in_docker_layout() {
        return PathBuf::from("/config/server.toml");
    }
    platform_config_path()
}

#[cfg(windows)]
fn platform_config_path() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from);
    base.join("Gameweaver").join("server.toml")
}

#[cfg(not(windows))]
fn platform_config_path() -> PathBuf {
    PathBuf::from("/etc/gameweaver/server.toml")
}

/// Directory holding the config file in use, or the platform config directory when no file is
/// loaded. The key-encryption key defaults to this directory, never the data directory.
pub fn config_dir(config_file: Option<&Path>) -> PathBuf {
    let file = config_file.map_or_else(default_config_path, Path::to_path_buf);
    match file.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// Data directory used when `paths.data_dir` is not set.
pub fn default_data_dir() -> PathBuf {
    if running_in_docker_layout() {
        return PathBuf::from("/data");
    }
    platform_data_dir()
}

#[cfg(windows)]
fn platform_data_dir() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from);
    base.join("Gameweaver").join("data")
}

#[cfg(not(windows))]
fn platform_data_dir() -> PathBuf {
    PathBuf::from("/var/lib/gameweaver")
}

/// The container images mount configuration at `/config` and state at `/data`.
fn running_in_docker_layout() -> bool {
    cfg!(unix) && Path::new("/config/server.toml").exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(toml_text: &str, env: &[(&str, &str)]) -> Result<ServerConfig, ConfigError> {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.toml");
        std::fs::write(&file, toml_text).unwrap();
        ServerConfig::load_with_env(
            Some(&file),
            env.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
        )
    }

    #[test]
    fn defaults_bind_loopback() {
        let c = load("", &[]).unwrap();
        assert!(c.http.bind.ip().is_loopback());
        assert_eq!(c.http.bind.port(), 7080);
        assert_eq!(c.woven.bind.port(), 7443);
    }

    #[test]
    fn local_addr_follows_the_configured_listener() {
        for (bind, local) in [
            ("0.0.0.0:7080", "127.0.0.1:7080"),
            ("[::]:9000", "[::1]:9000"),
            ("192.0.2.10:8080", "192.0.2.10:8080"),
        ] {
            let c = load("", &[("GW__HTTP__BIND", bind)]).unwrap();
            assert_eq!(c.http.local_addr(), local.parse().unwrap(), "{bind}");
        }
    }

    #[test]
    fn unknown_key_is_path_qualified() {
        let err = load("[http]\nbogus = 1\n", &[]).unwrap_err().to_string();
        assert!(err.contains("http"), "{err}");
        assert!(err.contains("bogus"), "{err}");
    }

    #[test]
    fn env_overlays_file() {
        let c = load(
            "[http]\nbody_limit_bytes = 10\n",
            &[
                ("GW__HTTP__BODY_LIMIT_BYTES", "99"),
                ("GW__LOG__FORMAT", "json"),
                ("GW__HTTP__TRUSTED_PROXIES", "[\"10.0.0.0/8\"]"),
                ("UNRELATED", "x"),
            ],
        )
        .unwrap();
        assert_eq!(c.http.body_limit_bytes, 99);
        assert_eq!(c.log.format, LogFormat::Json);
        assert_eq!(c.http.trusted_proxies.len(), 1);
    }

    #[test]
    fn bad_env_name_and_unknown_env_key_fail() {
        assert!(matches!(
            load("", &[("GW__HTTP", "x")]),
            Err(ConfigError::BadEnvName(_))
        ));
        assert!(load("", &[("GW__HTTP__NOPE", "x")]).is_err());
    }

    #[test]
    fn url_file_is_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let secret = dir.path().join("db");
        std::fs::write(&secret, "sqlite://example.db\n").unwrap();
        let text = format!("[database]\nurl_file = '{}'\n", secret.display());
        let c = load(&text, &[]).unwrap();
        assert_eq!(c.database_url(), "sqlite://example.db");
    }

    #[test]
    fn url_and_url_file_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let secret = dir.path().join("db");
        std::fs::write(&secret, "x").unwrap();
        let text = format!("[database]\nurl = 'a'\nurl_file = '{}'\n", secret.display());
        assert!(load(&text, &[]).is_err());
    }

    #[test]
    fn config_dir_is_the_config_file_directory() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.toml");
        assert_eq!(config_dir(Some(&file)), dir.path());
        assert_eq!(config_dir(Some(Path::new("server.toml"))), Path::new("."));
    }

    #[test]
    fn rejects_out_of_range_values() {
        assert!(load("[http]\nrequest_timeout_secs = 0\n", &[]).is_err());
        assert!(load("[http]\npublic_url = 'ftp://x'\n", &[]).is_err());
        assert!(load("[log]\nlevel = '[[['\n", &[]).is_err());
        assert!(load("[http.tls]\ncert_file = 'a.pem'\n", &[]).is_err());
    }

    #[test]
    fn password_hashing_floor_is_enforced() {
        let c = load("", &[]).unwrap();
        assert_eq!(c.security.password_memory_kib, 65536);
        assert_eq!(c.security.session_idle_minutes, 30);
        assert_eq!(c.security.session_absolute_hours, 168);
        let err = load("[security]\npassword_memory_kib = 8192\n", &[])
            .unwrap_err()
            .to_string();
        assert!(err.contains("security.password_memory_kib"), "{err}");
        assert!(load("[security]\npassword_iterations = 1\n", &[]).is_err());
        assert!(load("[security]\npassword_hash_concurrency = 0\n", &[]).is_err());
        assert!(
            load(
                "[security]\npassword_memory_kib = 19456\npassword_iterations = 2\n",
                &[]
            )
            .is_ok()
        );
    }
}
