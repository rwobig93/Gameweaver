//! Secret values read from files so they never appear in the config file or the environment.

use std::fmt;
use std::path::{Path, PathBuf};

/// A secret string whose `Debug` output is redacted and whose memory is zeroed on drop.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Wrap a value as a secret.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Return the secret value; callers must not log it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// Failure to load a secret file.
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    /// The file could not be read.
    #[error("cannot read secret file {}: {source}", path.display())]
    Read {
        /// The file that failed to load.
        path: PathBuf,
        /// The underlying I/O error.
        source: std::io::Error,
    },
    /// The file holds no value.
    #[error("secret file {} is empty", path.display())]
    Empty {
        /// The empty file.
        path: PathBuf,
    },
}

/// Read a secret from `path`, trimming trailing line breaks.
///
/// On Unix a warning is logged when the file is readable by other users or writable by the group.
pub fn read_secret_file(path: &Path) -> Result<Secret, SecretError> {
    let read_err = |source| SecretError::Read {
        path: path.to_path_buf(),
        source,
    };
    warn_on_loose_permissions(path).map_err(read_err)?;
    let raw = std::fs::read_to_string(path).map_err(read_err)?;
    let value = raw.trim_end_matches(['\r', '\n']);
    if value.is_empty() {
        return Err(SecretError::Empty {
            path: path.to_path_buf(),
        });
    }
    Ok(Secret::new(value))
}

#[cfg(unix)]
fn warn_on_loose_permissions(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path)?.permissions().mode() & 0o777;
    if mode & 0o007 != 0 {
        tracing::warn!(path = %path.display(), mode = format!("{mode:o}"), "secret file is readable by all users; use mode 0600 or 0640");
    } else if mode & 0o037 != 0 && mode & 0o640 != mode {
        tracing::warn!(path = %path.display(), mode = format!("{mode:o}"), "secret file permissions are looser than 0640");
    }
    Ok(())
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn warn_on_loose_permissions(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_trailing_newline_and_redacts_debug() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s");
        std::fs::write(&file, "value\n").unwrap();
        let secret = read_secret_file(&file).unwrap();
        assert_eq!(secret.expose(), "value");
        assert!(!format!("{secret:?}").contains("value"));
    }

    #[test]
    fn rejects_empty_and_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s");
        std::fs::write(&file, "\n").unwrap();
        assert!(matches!(
            read_secret_file(&file),
            Err(SecretError::Empty { .. })
        ));
        assert!(matches!(
            read_secret_file(&dir.path().join("missing")),
            Err(SecretError::Read { .. })
        ));
    }
}
