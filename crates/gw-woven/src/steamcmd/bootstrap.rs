//! Getting `SteamCMD` onto the host.
//!
//! Woven downloads Valve's archive over HTTPS (only from [`DOWNLOAD_HOST`], through the
//! SSRF-guarded client) into the archive directory, which the game account cannot read.
//! Valve publishes no checksum, so the SHA-256 seen first is recorded in `woven.db` and every
//! later copy is compared with it: a local copy that no longer matches is downloaded again,
//! and a download whose hash changed is used but logged as a warning, since Valve updates the
//! bootstrapper now and then.
//!
//! Each login's home gets its own unpacked copy: on Windows Woven unpacks it (the home
//! inherits the `SteamCMD` account's access); on Linux the `gw-steam@` unit does, as the
//! `SteamCMD` account (`relay::ensure_home`). On Linux the 32-bit runtime `SteamCMD` needs is
//! checked first and the missing distribution package named; nothing is installed.

use std::path::Path;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use gw_common::hash::{HashAlgorithm, Hasher};
use gw_common::net::{CallerHosts, HostAllowlist, NetClientBuilder, SharedAllowlist};
use gw_common::paths::Confined;

use super::errors::SteamError;
use super::layout::{DOWNLOAD_HOST, DOWNLOAD_URL, SteamLayout};
use crate::state::SettingsRepo;

/// Largest archive accepted.
pub const MAX_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;
/// The `woven.db` setting holding the recorded archive hash.
pub const PIN_SETTING: &str = "steamcmd.archive_sha256";

/// Fetches the `SteamCMD` archive.
pub trait ArchiveFetch: Send + Sync {
    /// The archive bytes.
    fn fetch(&self) -> BoxFuture<'_, Result<Vec<u8>, SteamError>>;
}

/// Downloads from Valve's CDN through the SSRF-guarded client, refusing every other host.
#[derive(Debug, Clone, Copy, Default)]
pub struct ValveDownload;

impl ArchiveFetch for ValveDownload {
    fn fetch(&self) -> BoxFuture<'_, Result<Vec<u8>, SteamError>> {
        Box::pin(async move {
            let failed = |e: &dyn std::fmt::Display| {
                SteamError::Bootstrap(format!("download {DOWNLOAD_URL}: {e}"))
            };
            let (list, _) = HostAllowlist::parse::<&str>(&[]);
            let client = NetClientBuilder::new(SharedAllowlist::new(list))
                .caller_hosts(CallerHosts::new(&[DOWNLOAD_HOST]))
                .build()
                .map_err(|e| failed(&e))?;
            let response = client
                .get(DOWNLOAD_URL)
                .map_err(|e| failed(&e))?
                .send(MAX_ARCHIVE_BYTES)
                .await
                .map_err(|e| failed(&e))?;
            if !response.status.is_success() {
                return Err(failed(&format!("HTTP {}", response.status)));
            }
            Ok(response.body)
        })
    }
}

/// Makes `SteamCMD` available for a login.
#[derive(Clone)]
pub struct Bootstrap {
    layout: SteamLayout,
    settings: SettingsRepo,
    fetch: Arc<dyn ArchiveFetch>,
    check_runtime: bool,
}

impl std::fmt::Debug for Bootstrap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bootstrap")
            .field("layout", &self.layout)
            .finish_non_exhaustive()
    }
}

impl Bootstrap {
    /// Bootstraps into `layout`, recording the archive hash in `settings`.
    pub fn new(layout: SteamLayout, settings: SettingsRepo, fetch: Arc<dyn ArchiveFetch>) -> Self {
        Self {
            layout,
            settings,
            fetch,
            check_runtime: cfg!(unix),
        }
    }

    /// Skip the Linux 32-bit runtime check (tests with a fake `SteamCMD`).
    #[must_use]
    pub const fn without_runtime_check(mut self) -> Self {
        self.check_runtime = false;
        self
    }

    /// Makes sure `SteamCMD` can run for the login home `home`.
    pub async fn ensure(&self, home: &str) -> Result<(), SteamError> {
        if self.check_runtime {
            check_32bit_runtime()?;
        }
        if self.layout.program(home).is_file() {
            return Ok(());
        }
        self.ensure_archive().await?;
        if cfg!(windows) {
            let layout = self.layout.clone();
            let home = home.to_owned();
            tokio::task::spawn_blocking(move || unpack_home(&layout, &home))
                .await
                .map_err(|e| SteamError::Io(e.to_string()))??;
        }
        Ok(())
    }

    /// Downloads the archive when it is missing or no longer matches the recorded hash.
    pub async fn ensure_archive(&self) -> Result<(), SteamError> {
        let path = self.layout.archive_path();
        let pinned = self
            .settings
            .get(PIN_SETTING)
            .await
            .map_err(|e| SteamError::Io(e.to_string()))?;
        if let Some(local) = file_digest(&path).await? {
            match &pinned {
                Some(pin) if *pin == local => return Ok(()),
                None => {
                    self.record(&local).await?;
                    return Ok(());
                }
                Some(_) => tracing::warn!(
                    path = %path.display(),
                    "the stored SteamCMD archive no longer matches its recorded hash; downloading it again"
                ),
            }
        }
        let bytes = self.fetch.fetch().await?;
        let mut hasher = Hasher::new(HashAlgorithm::Sha256);
        hasher.update(&bytes);
        let digest = hasher.finalize().to_hex();
        match &pinned {
            Some(pin) if *pin != digest => tracing::warn!(
                previous = %pin,
                current = %digest,
                "the SteamCMD archive from Valve changed since it was first downloaded"
            ),
            _ => {}
        }
        let dir = self.layout.archive_dir.clone();
        let bytes_len = bytes.len();
        tokio::task::spawn_blocking(move || -> Result<(), SteamError> {
            std::fs::create_dir_all(&dir)
                .map_err(|e| SteamError::Bootstrap(format!("create {}: {e}", dir.display())))?;
            let confined = Confined::open_root(&dir)
                .map_err(|e| SteamError::Bootstrap(format!("open {}: {e}", dir.display())))?;
            gw_common::atomic::write(&confined, SteamLayout::ARCHIVE, &bytes)
                .map_err(|e| SteamError::Bootstrap(format!("store the archive: {e}")))?;
            // The `gw-steam@` unit unpacks it as the `SteamCMD` account, through the group.
            #[cfg(unix)]
            std::fs::set_permissions(
                dir.join(SteamLayout::ARCHIVE),
                std::os::unix::fs::PermissionsExt::from_mode(0o640),
            )
            .map_err(|e| SteamError::Bootstrap(format!("open the archive to SteamCMD: {e}")))?;
            Ok(())
        })
        .await
        .map_err(|e| SteamError::Io(e.to_string()))??;
        tracing::info!(bytes = bytes_len, sha256 = %digest, "downloaded SteamCMD");
        self.record(&digest).await
    }

    async fn record(&self, digest: &str) -> Result<(), SteamError> {
        self.settings
            .set(PIN_SETTING, digest)
            .await
            .map_err(|e| SteamError::Io(e.to_string()))
    }
}

async fn file_digest(path: &Path) -> Result<Option<String>, SteamError> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || match std::fs::File::open(&path) {
        Ok(file) => gw_common::hash::digest_reader(file, HashAlgorithm::Sha256)
            .map(|d| Some(d.to_hex()))
            .map_err(|e| SteamError::Io(format!("read {}: {e}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(SteamError::Io(format!("read {}: {e}", path.display()))),
    })
    .await
    .map_err(|e| SteamError::Io(e.to_string()))?
}

/// Unpacks the archive into the home `home` (Windows; on Linux the task unit does it as the
/// `SteamCMD` account). A home that exists without the program is refused rather than
/// overwritten.
pub fn unpack_home(layout: &SteamLayout, home: &str) -> Result<(), SteamError> {
    let failed = |e: &dyn std::fmt::Display| SteamError::Bootstrap(format!("unpack SteamCMD: {e}"));
    std::fs::create_dir_all(&layout.root).map_err(|e| failed(&e))?;
    let root = Confined::open_root(&layout.root).map_err(|e| failed(&e))?;
    if root.kind(home).map_err(|e| failed(&e))?.is_some() {
        return Err(SteamError::Bootstrap(format!(
            "{} exists without {}; remove it so it is unpacked again",
            layout.home(home).display(),
            SteamLayout::PROGRAM
        )));
    }
    let archive = std::fs::File::open(layout.archive_path()).map_err(|e| failed(&e))?;
    let kind = if cfg!(windows) {
        gw_common::archive::ArchiveKind::Zip
    } else {
        gw_common::archive::ArchiveKind::TarGz
    };
    gw_common::archive::extract(
        archive,
        kind,
        &root,
        home,
        &gw_common::archive::ExtractOptions::default(),
    )
    .map_err(|e| failed(&e))?;
    std::fs::create_dir_all(layout.home(home).join("temp")).map_err(|e| failed(&e))?;
    Ok(())
}

/// Fails with the package to install when the 32-bit runtime `SteamCMD` needs is missing
/// (Linux; nothing to check elsewhere).
pub fn check_32bit_runtime() -> Result<(), SteamError> {
    const LOADERS: [&str; 4] = [
        "/lib/ld-linux.so.2",
        "/usr/lib/ld-linux.so.2",
        "/lib32/ld-linux.so.2",
        "/usr/lib32/ld-linux.so.2",
    ];
    const GCC: [&str; 6] = [
        "/usr/lib32/libgcc_s.so.1",
        "/lib32/libgcc_s.so.1",
        "/usr/lib/i386-linux-gnu/libgcc_s.so.1",
        "/lib/i386-linux-gnu/libgcc_s.so.1",
        "/usr/lib/libgcc_s.so.1",
        "/lib/libgcc_s.so.1",
    ];
    if cfg!(windows) {
        return Ok(());
    }
    let loader = LOADERS.iter().any(|p| is_elf32(Path::new(p)));
    let gcc = GCC.iter().any(|p| is_elf32(Path::new(p)));
    if loader && gcc {
        return Ok(());
    }
    let os_release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    Err(SteamError::MissingLibraries(package_hint(&os_release)))
}

// Whether `path` is a 32-bit ELF file (following links, as the loader does).
fn is_elf32(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0_u8; 5];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok_and(|()| head[..4] == *b"\x7fELF" && head[4] == 1)
}

/// What to install for `SteamCMD`'s 32-bit runtime on the distribution `/etc/os-release`
/// describes.
pub fn package_hint(os_release: &str) -> String {
    let field = |key: &str| {
        os_release
            .lines()
            .find_map(|l| l.strip_prefix(key))
            .map_or_else(String::new, |v| v.trim_matches('"').to_ascii_lowercase())
    };
    let id = field("ID=");
    let like = field("ID_LIKE=");
    let version = field("VERSION_ID=");
    let family = |name: &str| id == name || like.split_whitespace().any(|l| l == name);
    let base = "SteamCMD is a 32-bit program and this host lacks its 32-bit runtime";
    if family("debian") || family("ubuntu") {
        format!(
            "{base}; install it with `dpkg --add-architecture i386 && apt-get update && apt-get install lib32gcc-s1`"
        )
    } else if family("rhel") || family("fedora") || family("centos") {
        if id != "fedora"
            && version
                .split('.')
                .next()
                .and_then(|v| v.parse::<u32>().ok())
                >= Some(10)
        {
            format!(
                "{base}, and Enterprise Linux 10 ships no 32-bit packages: SteamCMD cannot run on this host"
            )
        } else {
            format!("{base}; install it with `dnf install glibc.i686 libstdc++.i686`")
        }
    } else if family("arch") {
        format!("{base}; enable the multilib repository and install `lib32-gcc-libs`")
    } else if family("suse") || family("opensuse") {
        format!("{base}; install `libgcc_s1-32bit` and `glibc-32bit`")
    } else {
        format!("{base}; install the 32-bit glibc and libgcc_s packages of your distribution")
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn package_hints_name_the_distribution_package() {
        assert!(
            package_hint("ID=ubuntu\nID_LIKE=debian\nVERSION_ID=\"24.04\"").contains("lib32gcc-s1")
        );
        assert!(package_hint("ID=debian\nVERSION_ID=\"13\"").contains("lib32gcc-s1"));
        assert!(package_hint("ID=fedora\nVERSION_ID=41").contains("glibc.i686"));
        assert!(
            package_hint("ID=\"rocky\"\nID_LIKE=\"rhel centos fedora\"\nVERSION_ID=\"9.5\"")
                .contains("glibc.i686")
        );
        assert!(
            package_hint("ID=\"rocky\"\nID_LIKE=\"rhel centos fedora\"\nVERSION_ID=\"10.0\"")
                .contains("cannot run")
        );
        assert!(package_hint("ID=arch").contains("lib32-gcc-libs"));
        assert!(package_hint("").contains("32-bit glibc"));
    }

    #[test]
    fn only_32_bit_elf_files_count() {
        let tmp = tempfile::tempdir().unwrap();
        let elf32 = tmp.path().join("a");
        let elf64 = tmp.path().join("b");
        std::fs::write(&elf32, b"\x7fELF\x01rest").unwrap();
        std::fs::write(&elf64, b"\x7fELF\x02rest").unwrap();
        assert!(is_elf32(&elf32));
        assert!(!is_elf32(&elf64));
        assert!(!is_elf32(&tmp.path().join("missing")));
    }
}
