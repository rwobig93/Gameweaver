//! Loading the per-launch IPC secret, never from argv or the environment.
//!
//! - Linux: the unit's credential `ipc-secret` (`LoadCredential=ipc-secret:<file>`), read from
//!   `$CREDENTIALS_DIRECTORY`. The variable only names the directory.
//! - Windows: the read end of a pipe Woven passed as an inherited handle (`--secret-handle`),
//!   read to the end and closed before the game starts.

use std::io::{self, Read};
use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use crate::protocol::{MAX_SECRET_LEN, MIN_SECRET_LEN};

/// Name of the systemd credential holding the secret.
pub const CREDENTIAL_NAME: &str = "ipc-secret";
/// Environment variable systemd sets to the unit's credentials directory.
pub const CREDENTIALS_DIRECTORY: &str = "CREDENTIALS_DIRECTORY";

/// Where the secret comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretSource {
    /// A systemd credentials directory.
    Credentials(PathBuf),
    /// An inherited pipe handle (Windows).
    Handle(usize),
}

/// The secret could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    /// No source was given.
    #[error(
        "no IPC secret: expected ${CREDENTIALS_DIRECTORY}/{CREDENTIAL_NAME} (Linux) or --secret-handle (Windows)"
    )]
    Missing,
    /// Reading failed.
    #[error("cannot read the IPC secret: {0}")]
    Read(#[from] io::Error),
    /// The secret has the wrong length.
    #[error("the IPC secret must be {MIN_SECRET_LEN} to {MAX_SECRET_LEN} bytes")]
    Length,
}

impl SecretSource {
    /// The source for this platform: the handle when given, otherwise the credentials
    /// directory from the environment.
    pub fn detect(handle: Option<usize>) -> Result<Self, SecretError> {
        if let Some(handle) = handle {
            return Ok(Self::Handle(handle));
        }
        std::env::var_os(CREDENTIALS_DIRECTORY)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .map(Self::Credentials)
            .ok_or(SecretError::Missing)
    }

    /// Reads the secret.
    pub fn load(&self) -> Result<Zeroizing<Vec<u8>>, SecretError> {
        let secret = match self {
            Self::Credentials(dir) => read_file(&dir.join(CREDENTIAL_NAME))?,
            #[cfg(windows)]
            Self::Handle(value) => {
                crate::ffi_windows::read_inherited_secret(*value, MAX_SECRET_LEN)?
            }
            #[cfg(not(windows))]
            Self::Handle(_) => {
                return Err(SecretError::Read(io::Error::other(
                    "--secret-handle is only used on Windows",
                )));
            }
        };
        if !(MIN_SECRET_LEN..=MAX_SECRET_LEN).contains(&secret.len()) {
            return Err(SecretError::Length);
        }
        Ok(secret)
    }
}

fn read_file(path: &Path) -> io::Result<Zeroizing<Vec<u8>>> {
    let file = std::fs::File::open(path)?;
    let mut secret = Zeroizing::new(Vec::with_capacity(MAX_SECRET_LEN));
    file.take(MAX_SECRET_LEN as u64 + 1)
        .read_to_end(&mut secret)?;
    Ok(secret)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_credential_and_checks_its_length() {
        let dir = tempfile::tempdir().unwrap();
        let source = SecretSource::Credentials(dir.path().to_path_buf());
        assert!(matches!(source.load(), Err(SecretError::Read(_))));
        std::fs::write(dir.path().join(CREDENTIAL_NAME), [9_u8; 32]).unwrap();
        assert_eq!(source.load().unwrap().as_slice(), &[9_u8; 32]);
        std::fs::write(dir.path().join(CREDENTIAL_NAME), [9_u8; 31]).unwrap();
        assert!(matches!(source.load(), Err(SecretError::Length)));
        std::fs::write(
            dir.path().join(CREDENTIAL_NAME),
            vec![9_u8; MAX_SECRET_LEN + 1],
        )
        .unwrap();
        assert!(matches!(source.load(), Err(SecretError::Length)));
    }

    #[cfg(windows)]
    #[test]
    fn reads_a_secret_from_an_inherited_pipe_handle() {
        use std::os::windows::io::IntoRawHandle;
        let handle = crate::ffi_windows::inheritable_secret_pipe(&[5_u8; 40]).unwrap();
        let value = handle.into_raw_handle() as usize;
        let secret = SecretSource::Handle(value).load().unwrap();
        assert_eq!(secret.as_slice(), &[5_u8; 40]);
    }
}
