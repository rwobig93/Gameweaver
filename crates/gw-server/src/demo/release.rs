//! The release a demo server presents as itself: its version and install kind, the Woven
//! bundled with it and an update check that already ran, so the updates page looks like one of
//! an installed release without the server asking anyone.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Context;
use gw_common::hash::{HashAlgorithm, digest_reader};
use gw_update::manifest::ArtifactKey;
use gw_update::{InstallKind, Version};
use jiff::Timestamp;

use super::clock::DemoClock;
use crate::config::ServerConfig;
use crate::updates::check::{CheckCache, LatestRelease, UpdateCheckResult};
use crate::updates::{Install, UpdatePaths};
use crate::woven::bundle::{BundleEntry, VerifiedBundle};

/// The release a demo server and its up-to-date hosts present.
pub(super) const RELEASE: &str = "1.4.0";
/// The release the update check found.
const NEXT_RELEASE: &str = "1.5.0";
/// Makes a server built with the `demo` feature present [`RELEASE`] instead of its own
/// version, so hosts have an update to show.
const RELEASE_ENV: &str = "GW_DEMO_RELEASE";

/// Listed files of the bundle: key, file name behind `gameweaver-woven-<version>-` for
/// packages, and size in bytes.
const PACKAGES: [(&str, &str, u64); 6] = [
    (
        "woven-tarball-x86_64-unknown-linux-musl",
        "x86_64-unknown-linux-musl.tar.gz",
        14_812_304,
    ),
    (
        "woven-tarball-aarch64-unknown-linux-musl",
        "aarch64-unknown-linux-musl.tar.gz",
        13_960_881,
    ),
    (
        "woven-deb-x86_64-unknown-linux-musl",
        "amd64.deb",
        14_655_120,
    ),
    (
        "woven-rpm-x86_64-unknown-linux-musl",
        "x86_64.rpm",
        14_701_562,
    ),
    (
        "woven-zip-x86_64-pc-windows-msvc",
        "x86_64-pc-windows-msvc.zip",
        12_934_417,
    ),
    (
        "woven-nsis-x86_64-pc-windows-msvc",
        "x86_64-pc-windows-msvc.exe",
        11_208_736,
    ),
];
const TOOLS: [(&str, &str, u64); 4] = [
    ("install-sh", "install.sh", 48_211),
    ("install-ps1", "install.ps1", 52_094),
    (
        "verifier-x86_64-unknown-linux-musl",
        "gw-verify-x86_64-unknown-linux-musl",
        1_402_880,
    ),
    (
        "verifier-x86_64-pc-windows-msvc",
        "gw-verify-x86_64-pc-windows-msvc.exe",
        1_187_328,
    ),
];

/// What a server presents about its own release.
pub(crate) struct PresentedRelease {
    pub version: Version,
    pub install: Install,
}

/// The release to present instead of the built one, when asked for.
pub(crate) fn presented_release() -> Option<PresentedRelease> {
    if std::env::var_os(RELEASE_ENV).is_none_or(|value| value != "1") {
        return None;
    }
    Some(PresentedRelease {
        version: Version::parse(RELEASE).ok()?,
        install: Install::Managed(InstallKind::Tarball),
    })
}

impl PresentedRelease {
    /// The Woven bundle in `dir`. Its files do not exist, so a download of one fails.
    pub(crate) fn bundle(&self, dir: PathBuf) -> anyhow::Result<VerifiedBundle> {
        let packages = PACKAGES.map(|(key, suffix, size)| {
            let name = format!("gameweaver-woven-{}-{suffix}", self.version);
            (key, name, size)
        });
        let tools = TOOLS.map(|(key, name, size)| (key, name.to_owned(), size));
        let mut entries = BTreeMap::new();
        for (key, file_name, size) in packages.into_iter().chain(tools) {
            let key = ArtifactKey::parse(key).context("the demo bundle has an unknown file")?;
            let sha256 = digest_reader(&mut file_name.as_bytes(), HashAlgorithm::Sha256)
                .context("cannot hash a demo file name")?
                .to_hex();
            entries.insert(
                key,
                BundleEntry {
                    key,
                    file_name,
                    sha256,
                    size,
                },
            );
        }
        Ok(VerifiedBundle {
            version: self.version.clone(),
            dir,
            entries,
            manifest: Vec::new(),
            signature: Vec::new(),
            notes_url: None,
            verified_at: Timestamp::from_millisecond(DemoClock::current().millis_ago(0))?,
            signer: None,
            warnings: Vec::new(),
        })
    }
}

/// Store the result of an update check that found [`NEXT_RELEASE`].
pub(super) fn record_check(config: &Path, clock: DemoClock) -> anyhow::Result<()> {
    let config = ServerConfig::load(Some(config)).context("cannot read the server config")?;
    super::write_private(
        &UpdatePaths::for_config(&config).check_cache(),
        &serde_json::to_vec_pretty(&check(clock))?,
    )
}

pub(super) fn check(clock: DemoClock) -> CheckCache {
    CheckCache {
        checked_at: Some(clock.ago(180)),
        result: Some(UpdateCheckResult::Available),
        latest: Some(LatestRelease {
            version: NEXT_RELEASE.to_owned(),
            released_at: clock.ago(2 * 24 * 60),
            notes_url: Some(format!("https://example.com/releases/{NEXT_RELEASE}")),
        }),
        notified_version: Some(NEXT_RELEASE.to_owned()),
        ..CheckCache::default()
    }
}
