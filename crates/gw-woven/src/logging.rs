//! Logging set-up and the [`Sensitive`] redaction wrapper.

use std::fmt;

use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// Rolling log files kept on Windows: one per day for two weeks.
#[cfg(windows)]
pub const LOG_FILES_KEPT: usize = 14;

/// Text that replaces a [`Sensitive`] value in every output.
pub const REDACTED: &str = "[redacted]";

/// A value that must never reach a log line, error message or console output.
///
/// `Debug` and `Display` print [`REDACTED`]; the value is reachable only through
/// [`Sensitive::expose`].
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Sensitive<T>(T);

impl<T> Sensitive<T> {
    /// Wrap `value`.
    pub fn new(value: T) -> Self {
        Self(value)
    }

    /// The wrapped value, for the code that needs it (never for formatting).
    #[cfg_attr(not(test), allow(dead_code, reason = "used by the connection code"))]
    pub fn expose(&self) -> &T {
        &self.0
    }
}

impl<T> fmt::Debug for Sensitive<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl<T> fmt::Display for Sensitive<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

/// Where log lines go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogTarget {
    /// Standard error, with timestamps; `--console` and CLI commands.
    Console,
    /// Standard output without timestamps; journald adds them under systemd.
    Journal,
    /// A daily rolling file in this directory, keeping [`LOG_FILES_KEPT`] files.
    #[cfg(windows)]
    RollingFile(std::path::PathBuf),
}

/// Keeps the non-blocking file writer flushing until dropped.
#[derive(Debug)]
pub struct LogGuard {
    #[cfg(windows)]
    _worker: Option<tracing_appender::non_blocking::WorkerGuard>,
}

/// Install the global subscriber.
pub fn init(level: &str, target: &LogTarget) -> anyhow::Result<LogGuard> {
    let filter = EnvFilter::try_new(level)?;
    let registry = tracing_subscriber::registry().with(filter);
    match target {
        LogTarget::Console => {
            registry
                .with(
                    tracing_subscriber::fmt::layer()
                        .with_writer(std::io::stderr)
                        .with_ansi(false),
                )
                .try_init()?;
        }
        LogTarget::Journal => {
            registry
                .with(
                    tracing_subscriber::fmt::layer()
                        .with_writer(std::io::stdout)
                        .with_ansi(false)
                        .without_time(),
                )
                .try_init()?;
        }
        #[cfg(windows)]
        LogTarget::RollingFile(dir) => {
            let (writer, worker) = tracing_appender::non_blocking(rolling_file(dir)?);
            registry
                .with(
                    tracing_subscriber::fmt::layer()
                        .with_writer(writer)
                        .with_ansi(false),
                )
                .try_init()?;
            return Ok(LogGuard {
                _worker: Some(worker),
            });
        }
    }
    Ok(LogGuard {
        #[cfg(windows)]
        _worker: None,
    })
}

/// Daily `gw-woven.<date>.log` files in `dir`, pruned to [`LOG_FILES_KEPT`].
#[cfg(windows)]
pub fn rolling_file(
    dir: &std::path::Path,
) -> anyhow::Result<tracing_appender::rolling::RollingFileAppender> {
    use anyhow::Context;

    tracing_appender::rolling::RollingFileAppender::builder()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("gw-woven")
        .filename_suffix("log")
        .max_log_files(LOG_FILES_KEPT)
        .build(dir)
        .with_context(|| format!("cannot open the log directory {}", dir.display()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn sensitive_values_are_redacted_in_every_format() {
        #[derive(Debug)]
        #[allow(dead_code)]
        struct Holder {
            name: &'static str,
            secret: Sensitive<Vec<u8>>,
        }

        let value = Sensitive::new(String::from("material that must stay private"));
        assert_eq!(format!("{value}"), REDACTED);
        assert_eq!(format!("{value:?}"), REDACTED);
        assert_eq!(format!("{value:#?}"), REDACTED);
        assert_eq!(value.expose(), "material that must stay private");

        let holder = Holder {
            name: "client.key",
            secret: Sensitive::new(vec![1, 2, 3]),
        };
        let printed = format!("{holder:?}");
        assert!(
            printed.contains(REDACTED) && !printed.contains("[1, 2, 3]"),
            "{printed}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn rolling_file_writes_into_the_log_dir() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let mut appender = rolling_file(dir.path()).unwrap();
        appender.write_all(b"line\n").unwrap();
        appender.flush().unwrap();
        let files: Vec<std::path::PathBuf> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(files.len(), 1, "{files:?}");
        let name = files[0].file_name().unwrap().to_string_lossy();
        assert!(name.starts_with("gw-woven."), "{files:?}");
        assert_eq!(files[0].extension().and_then(|e| e.to_str()), Some("log"));
    }
}
