//! The key-encryption key (KEK): where it is found, how it is loaded and how a new one is
//! written.
//!
//! The KEK lives with the configuration, never in the data directory, so database backups
//! and copies of `data_dir` do not carry it. Files hold 64 hex characters, except `.dpapi`
//! files on Windows, which hold the 32 key bytes protected by DPAPI in machine scope.

use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};

use aws_lc_rs::aead::{AES_256_GCM, Aad, NONCE_LEN, Nonce, RandomizedNonceKey};
use aws_lc_rs::digest;
use zeroize::Zeroizing;

use crate::config::ServerConfig;
use crate::config::secrets::read_secret_file;

/// Length of the KEK and of every data key, in bytes.
pub const KEY_LEN: usize = 32;

/// File name of the systemd credential (`LoadCredential=gw-kek:...`).
pub const SYSTEMD_CREDENTIAL: &str = "gw-kek";

/// Docker secret mounted by the container image's compose example.
pub const DOCKER_SECRET: &str = "/run/secrets/gw_kek";

/// Extension marking a DPAPI-protected KEK file.
pub const DPAPI_EXTENSION: &str = "dpapi";

const KEY_ID_DOMAIN: &[u8] = b"gameweaver/kek-id/v1";
const WRAP_DOMAIN: &[u8] = b"gameweaver/dek/v1";

/// Failure to find, read, write or use the KEK.
#[derive(Debug, thiserror::Error)]
pub enum KekError {
    /// The KEK file could not be read.
    #[error("cannot read the key-encryption key from {}: {reason}", path.display())]
    Read {
        /// The KEK file.
        path: PathBuf,
        /// What went wrong; never contains key material.
        reason: String,
    },
    /// The KEK file holds something other than a 32-byte key.
    #[error(
        "the key-encryption key in {} is invalid: expected {KEY_LEN} bytes as 64 hex characters",
        path.display()
    )]
    Format {
        /// The KEK file.
        path: PathBuf,
    },
    /// A new KEK file could not be created.
    #[error("cannot create the key-encryption key at {}: {error}", path.display())]
    Create {
        /// Target path.
        path: PathBuf,
        /// The underlying error, shown in the message rather than chained as a source.
        error: std::io::Error,
    },
    /// DPAPI-protected files are only readable on Windows.
    #[error("{} is DPAPI-protected and can only be used on Windows", path.display())]
    DpapiUnsupported {
        /// The KEK file.
        path: PathBuf,
    },
    /// The system random generator failed.
    #[error("the system random number generator failed")]
    Random,
    /// The crypto library rejected the key.
    #[error("the key-encryption key could not be initialised")]
    Init,
}

/// Raw key bytes, zeroed on drop and redacted in `Debug`.
pub struct KeyMaterial(Zeroizing<[u8; KEY_LEN]>);

impl KeyMaterial {
    /// Fresh random key from the system generator.
    pub fn generate() -> Result<Self, KekError> {
        let mut bytes = Zeroizing::new([0_u8; KEY_LEN]);
        aws_lc_rs::rand::fill(bytes.as_mut_slice()).map_err(|_| KekError::Random)?;
        Ok(Self(bytes))
    }

    /// Key from exactly [`KEY_LEN`] bytes.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let array: [u8; KEY_LEN] = bytes.try_into().ok()?;
        Some(Self(Zeroizing::new(array)))
    }

    /// Key from 64 hex characters, ignoring surrounding whitespace.
    pub fn from_hex(text: &str) -> Option<Self> {
        let text = text.trim().as_bytes();
        if text.len() != KEY_LEN * 2 {
            return None;
        }
        let mut bytes = Zeroizing::new([0_u8; KEY_LEN]);
        for (out, pair) in bytes.iter_mut().zip(text.as_chunks::<2>().0) {
            *out = (hex_value(pair[0])? << 4) | hex_value(pair[1])?;
        }
        Some(Self(bytes))
    }

    /// Lowercase hex encoding in a buffer that is zeroed on drop.
    pub fn to_hex(&self) -> Zeroizing<String> {
        let mut out = Zeroizing::new(String::with_capacity(KEY_LEN * 2));
        push_hex(&mut out, self.0.as_slice());
        out
    }

    pub(crate) fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }
}

impl fmt::Debug for KeyMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("KeyMaterial([redacted])")
    }
}

fn push_hex(out: &mut String, bytes: &[u8]) {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    for byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
}

fn hex_value(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// The loaded key-encryption key. It wraps and unwraps data keys with AES-256-GCM and a
/// random 96-bit nonce per wrap.
pub struct Kek {
    key: RandomizedNonceKey,
    id: String,
}

impl Kek {
    /// Build the KEK from key material.
    pub fn new(material: &KeyMaterial) -> Result<Self, KekError> {
        let key = RandomizedNonceKey::new(&AES_256_GCM, material.as_bytes())
            .map_err(|_| KekError::Init)?;
        Ok(Self {
            key,
            id: key_id(material),
        })
    }

    /// Short public identifier derived from the key (16 hex characters of a domain-separated
    /// SHA-256). Stored next to each wrapped data key to detect a wrong or rotated KEK.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Encrypt a data key; the result is `nonce || ciphertext || tag`. `binding` is the
    /// digest of the secret's owner, so a wrapped key cannot be moved to another owner.
    pub(crate) fn wrap(&self, dek: &KeyMaterial, binding: &[u8]) -> Option<Vec<u8>> {
        let mut buf = Zeroizing::new(Vec::with_capacity(KEY_LEN + AES_256_GCM.tag_len()));
        buf.extend_from_slice(dek.as_bytes());
        let nonce = self
            .key
            .seal_in_place_append_tag(Aad::from(wrap_aad(binding)), &mut *buf)
            .ok()?;
        let mut out = Vec::with_capacity(NONCE_LEN + buf.len());
        out.extend_from_slice(nonce.as_ref());
        out.extend_from_slice(&buf);
        Some(out)
    }

    /// Decrypt a data key produced by [`Kek::wrap`] with the same `binding`.
    pub(crate) fn unwrap(&self, wrapped: &[u8], binding: &[u8]) -> Option<KeyMaterial> {
        if wrapped.len() != NONCE_LEN + KEY_LEN + AES_256_GCM.tag_len() {
            return None;
        }
        let (nonce, sealed) = wrapped.split_at(NONCE_LEN);
        let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
        let mut buf = Zeroizing::new(sealed.to_vec());
        let plain = self
            .key
            .open_in_place(nonce, Aad::from(wrap_aad(binding)), &mut buf)
            .ok()?;
        KeyMaterial::from_bytes(plain)
    }
}

impl fmt::Debug for Kek {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Kek")
            .field("id", &self.id)
            .field("key", &"[redacted]")
            .finish()
    }
}

fn key_id(material: &KeyMaterial) -> String {
    let mut ctx = digest::Context::new(&digest::SHA256);
    ctx.update(KEY_ID_DOMAIN);
    ctx.update(material.as_bytes());
    let digest = ctx.finish();
    let mut id = String::with_capacity(16);
    push_hex(&mut id, &digest.as_ref()[..8]);
    id
}

fn wrap_aad(binding: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(WRAP_DOMAIN.len() + binding.len());
    aad.extend_from_slice(WRAP_DOMAIN);
    aad.extend_from_slice(binding);
    aad
}

/// Where a KEK was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KekOrigin {
    /// `security.kek_file`.
    ConfigFile,
    /// `$CREDENTIALS_DIRECTORY/gw-kek` from systemd.
    SystemdCredential,
    /// The `gw_kek` Docker secret.
    DockerSecret,
    /// The default file in the config directory.
    DefaultFile,
}

/// Result of [`KekLocator::locate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KekLocation {
    /// An existing KEK file.
    Found {
        /// The file.
        path: PathBuf,
        /// Which source it came from.
        origin: KekOrigin,
    },
    /// No KEK exists; a new one belongs at `target`.
    Missing {
        /// `security.kek_file` when set, otherwise the default file.
        target: PathBuf,
    },
}

/// The KEK sources in the order they are tried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KekLocator {
    /// `security.kek_file`.
    pub configured: Option<PathBuf>,
    /// systemd credentials directory (`$CREDENTIALS_DIRECTORY`).
    pub credentials_dir: Option<PathBuf>,
    /// Docker secret file.
    pub docker_secret: Option<PathBuf>,
    /// Default file in the config directory.
    pub default_path: PathBuf,
}

impl KekLocator {
    /// Sources for `config`, with the default file in `config_dir` and the systemd and Docker
    /// locations taken from the environment.
    pub fn new(config: &ServerConfig, config_dir: &Path) -> Self {
        Self {
            configured: config.security.kek_file.clone(),
            credentials_dir: std::env::var_os("CREDENTIALS_DIRECTORY")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            docker_secret: cfg!(unix).then(|| PathBuf::from(DOCKER_SECRET)),
            default_path: Self::default_path_in(config_dir),
        }
    }

    /// Default KEK file for a config directory: `kek.dpapi` on Windows, `kek` elsewhere.
    pub fn default_path_in(config_dir: &Path) -> PathBuf {
        if cfg!(windows) {
            config_dir.join(format!("kek.{DPAPI_EXTENSION}"))
        } else {
            config_dir.join("kek")
        }
    }

    /// The file a new KEK is written to when none is found.
    pub fn generation_target(&self) -> &Path {
        self.configured.as_deref().unwrap_or(&self.default_path)
    }

    /// Find the first existing KEK file.
    pub fn locate(&self) -> KekLocation {
        let systemd = self
            .credentials_dir
            .as_ref()
            .map(|dir| dir.join(SYSTEMD_CREDENTIAL));
        let candidates = [
            (self.configured.clone(), KekOrigin::ConfigFile),
            (systemd, KekOrigin::SystemdCredential),
            (self.docker_secret.clone(), KekOrigin::DockerSecret),
            (Some(self.default_path.clone()), KekOrigin::DefaultFile),
        ];
        for (path, origin) in candidates {
            let Some(path) = path else { continue };
            if path.is_file() {
                return KekLocation::Found { path, origin };
            }
            // A configured file that is missing is generated in place rather than silently
            // replaced by a lower-priority source.
            if origin == KekOrigin::ConfigFile {
                break;
            }
        }
        KekLocation::Missing {
            target: self.generation_target().to_path_buf(),
        }
    }
}

fn is_dpapi(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(DPAPI_EXTENSION))
}

/// Read the KEK material from `path`.
pub fn read_material(path: &Path) -> Result<KeyMaterial, KekError> {
    if is_dpapi(path) {
        return read_dpapi(path);
    }
    let secret = read_secret_file(path).map_err(|e| KekError::Read {
        path: path.to_path_buf(),
        reason: e.to_string(),
    })?;
    KeyMaterial::from_hex(secret.expose()).ok_or_else(|| KekError::Format {
        path: path.to_path_buf(),
    })
}

/// Load the KEK from `path`.
pub fn load(path: &Path) -> Result<Kek, KekError> {
    Kek::new(&read_material(path)?)
}

#[cfg(windows)]
fn read_dpapi(path: &Path) -> Result<KeyMaterial, KekError> {
    super::kek_windows::read(path)
}

#[cfg(not(windows))]
fn read_dpapi(path: &Path) -> Result<KeyMaterial, KekError> {
    Err(KekError::DpapiUnsupported {
        path: path.to_path_buf(),
    })
}

/// Generate a new KEK and write it to `path`, which must not exist yet.
///
/// On Unix the file is created with mode 0400 for the current user. On Windows it gets a
/// protected ACL for `SYSTEM`, `Administrators` and the creating account, and `.dpapi` files
/// are protected with DPAPI in machine scope. The parent directory must already exist.
pub fn generate(path: &Path) -> Result<Kek, KekError> {
    let material = KeyMaterial::generate()?;
    write_new(path, &material)?;
    Kek::new(&material)
}

/// Write `material` to a new file at `path`.
pub fn write_new(path: &Path, material: &KeyMaterial) -> Result<(), KekError> {
    let create_err = |error| KekError::Create {
        path: path.to_path_buf(),
        error,
    };
    let content: Zeroizing<Vec<u8>> = if is_dpapi(path) {
        Zeroizing::new(protect_dpapi(path, material)?)
    } else {
        let hex = material.to_hex();
        let mut line = Zeroizing::new(Vec::with_capacity(hex.len() + 1));
        line.extend_from_slice(hex.as_bytes());
        line.push(b'\n');
        line
    };
    let mut file = create_owner_only(path).map_err(create_err)?;
    let written = restrict_acl(path)
        .and_then(|()| file.write_all(&content))
        .and_then(|()| file.sync_all());
    if let Err(error) = written {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(create_err(error));
    }
    Ok(())
}

#[cfg(windows)]
fn protect_dpapi(_path: &Path, material: &KeyMaterial) -> Result<Vec<u8>, KekError> {
    super::kek_windows::protect(material)
}

#[cfg(not(windows))]
fn protect_dpapi(path: &Path, _material: &KeyMaterial) -> Result<Vec<u8>, KekError> {
    Err(KekError::DpapiUnsupported {
        path: path.to_path_buf(),
    })
}

#[cfg(unix)]
fn create_owner_only(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o400)
        .open(path)
}

#[cfg(not(unix))]
fn create_owner_only(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

#[cfg(windows)]
fn restrict_acl(path: &Path) -> std::io::Result<()> {
    super::kek_windows::restrict(path)
}

#[cfg(not(windows))]
#[allow(clippy::unnecessary_wraps)]
fn restrict_acl(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Whether `path` lies inside `data_dir`, comparing resolved paths where they exist.
pub fn is_inside(path: &Path, data_dir: &Path) -> bool {
    match (std::fs::canonicalize(path), std::fs::canonicalize(data_dir)) {
        (Ok(file), Ok(dir)) => file.starts_with(dir),
        _ => match (std::path::absolute(path), std::path::absolute(data_dir)) {
            (Ok(file), Ok(dir)) => normalise(&file).starts_with(normalise(&dir)),
            _ => false,
        },
    }
}

fn normalise(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Warning logged when the KEK sits in the data directory, where backups would copy it.
pub fn data_dir_warning(path: &Path, data_dir: &Path) -> Option<String> {
    is_inside(path, data_dir).then(|| {
        format!(
            "the key-encryption key {} is inside the data directory {}; backups of the data directory then include the key that decrypts them - move it to the config directory",
            path.display(),
            data_dir.display()
        )
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn hex_round_trip_and_rejects_bad_input() {
        let material = KeyMaterial::generate().unwrap();
        let hex = material.to_hex();
        let back = KeyMaterial::from_hex(&format!("  {}\n", hex.as_str())).unwrap();
        assert_eq!(back.as_bytes(), material.as_bytes());
        assert!(KeyMaterial::from_hex(&hex[..62]).is_none());
        let mut bad = hex.to_string();
        bad.replace_range(0..1, "g");
        assert!(KeyMaterial::from_hex(&bad).is_none());
    }

    #[test]
    fn debug_never_prints_key_material() {
        let material = KeyMaterial::generate().unwrap();
        let hex = material.to_hex();
        let kek = Kek::new(&material).unwrap();
        for text in [format!("{material:?}"), format!("{kek:?}")] {
            assert!(text.contains("[redacted]"), "{text}");
            assert!(!text.contains(&hex[..16]), "{text}");
        }
    }

    #[test]
    fn key_id_is_stable_and_distinct() {
        let a = KeyMaterial::generate().unwrap();
        let b = KeyMaterial::generate().unwrap();
        let a_again = KeyMaterial::from_bytes(a.as_bytes()).unwrap();
        assert_eq!(Kek::new(&a).unwrap().id(), Kek::new(&a_again).unwrap().id());
        assert_ne!(Kek::new(&a).unwrap().id(), Kek::new(&b).unwrap().id());
        assert_eq!(Kek::new(&a).unwrap().id().len(), 16);
    }

    #[test]
    fn wrap_is_bound_to_key_and_binding() {
        let kek = Kek::new(&KeyMaterial::generate().unwrap()).unwrap();
        let other = Kek::new(&KeyMaterial::generate().unwrap()).unwrap();
        let dek = KeyMaterial::generate().unwrap();
        let wrapped = kek.wrap(&dek, b"owner-a").unwrap();
        assert_ne!(
            kek.wrap(&dek, b"owner-a").unwrap(),
            wrapped,
            "nonce is random"
        );
        assert_eq!(
            kek.unwrap(&wrapped, b"owner-a").unwrap().as_bytes(),
            dek.as_bytes()
        );
        assert!(kek.unwrap(&wrapped, b"owner-b").is_none());
        assert!(other.unwrap(&wrapped, b"owner-a").is_none());
    }

    #[test]
    fn locate_prefers_sources_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, "x").unwrap();
            path
        };
        let creds = dir.path().join("creds");
        std::fs::create_dir(&creds).unwrap();
        let mut locator = KekLocator {
            configured: None,
            credentials_dir: Some(creds.clone()),
            docker_secret: Some(dir.path().join("docker")),
            default_path: dir.path().join("default"),
        };
        assert_eq!(
            locator.locate(),
            KekLocation::Missing {
                target: dir.path().join("default")
            }
        );
        let default = file("default");
        assert_eq!(
            locator.locate(),
            KekLocation::Found {
                path: default,
                origin: KekOrigin::DefaultFile
            }
        );
        let docker = file("docker");
        assert!(matches!(locator.locate(), KekLocation::Found { path, .. } if path == docker));
        std::fs::write(creds.join(SYSTEMD_CREDENTIAL), "x").unwrap();
        assert!(matches!(
            locator.locate(),
            KekLocation::Found {
                origin: KekOrigin::SystemdCredential,
                ..
            }
        ));
        locator.configured = Some(dir.path().join("configured"));
        assert_eq!(
            locator.locate(),
            KekLocation::Missing {
                target: dir.path().join("configured")
            }
        );
        let configured = file("configured");
        assert_eq!(
            locator.locate(),
            KekLocation::Found {
                path: configured,
                origin: KekOrigin::ConfigFile
            }
        );
    }

    #[test]
    fn generate_writes_a_loadable_key_and_refuses_to_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kek");
        let kek = generate(&path).unwrap();
        assert_eq!(load(&path).unwrap().id(), kek.id());
        assert!(matches!(generate(&path), Err(KekError::Create { .. })));
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.trim().len(), 64);
    }

    #[cfg(unix)]
    #[test]
    fn generated_file_is_owner_read_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kek");
        generate(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o400);
    }

    #[test]
    fn data_dir_containment() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir(&data).unwrap();
        assert!(is_inside(&data.join("kek"), &data));
        assert!(is_inside(&data.join("sub").join("..").join("kek"), &data));
        assert!(!is_inside(&dir.path().join("kek"), &data));
        assert!(data_dir_warning(&data.join("kek"), &data).is_some());
        assert!(data_dir_warning(&dir.path().join("kek"), &data).is_none());
    }
}
