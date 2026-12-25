//! The signed release manifest: schema, artifact keys and validation.
//!
//! Two manifests share this schema and are told apart by `scope`: the release manifest
//! (`manifest.json`, every component, https URLs) and the Woven bundle manifest
//! (`woven-bundle.json`, shipped inside the server packages, bare file names). Artifact keys
//! name the component, the install kind and the target triple, so an artifact can only be
//! applied by an install of that kind on that target.

use std::collections::BTreeMap;
use std::fmt;

use jiff::Timestamp;
use semver::Version;
use serde::{Deserialize, Serialize};

/// Manifest format this build reads and writes.
pub const SCHEMA: u32 = 1;
/// The `product` every manifest and key statement names.
pub const PRODUCT: &str = "gameweaver";
/// Most artifact entries in one manifest.
pub const MAX_ARTIFACTS: usize = 256;
/// Longest accepted artifact or notes URL.
pub const MAX_URL_LEN: usize = 2048;
/// Longest accepted artifact file name.
pub const MAX_FILE_NAME_LEN: usize = 255;

/// Why a manifest failed the schema check. Messages never quote manifest values beyond
/// artifact keys and versions.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SchemaError {
    /// Not valid JSON or a field has the wrong type.
    #[error("the manifest is not valid JSON for schema 1: {0}")]
    Json(String),
    /// Unsupported `schema` value.
    #[error("unsupported manifest schema {0}")]
    Schema(u32),
    /// Wrong `product`.
    #[error("the manifest is not for gameweaver")]
    Product,
    /// Unknown `scope`.
    #[error("unknown manifest scope")]
    Scope,
    /// Unknown `channel`.
    #[error("unknown release channel")]
    Channel,
    /// A version is not semver or carries build metadata.
    #[error("{0} is not a plain semantic version")]
    Version(&'static str),
    /// `min_version_allowed` is above `version`.
    #[error("min_version_allowed is above the manifest version")]
    FloorAboveVersion,
    /// `released_at` is not an RFC 3339 timestamp.
    #[error("released_at is not an RFC 3339 timestamp")]
    ReleasedAt,
    /// The notes URL is not a plain https URL.
    #[error("notes_url is not an https URL")]
    NotesUrl,
    /// No artifacts, or more than [`MAX_ARTIFACTS`].
    #[error("the manifest must list between 1 and 256 artifacts")]
    ArtifactCount,
    /// An artifact key does not follow `<component>-<kind>-<target-triple>`.
    #[error("unknown artifact key `{0}`")]
    ArtifactKey(String),
    /// The kind cannot run on the target (for example a deb for Windows).
    #[error("artifact `{0}` pairs an install kind with a target it cannot run on")]
    KindTarget(String),
    /// The entry is not allowed in a manifest of this scope.
    #[error("artifact `{0}` is not allowed in a {1} manifest")]
    NotInScope(String, Scope),
    /// The URL does not fit the scope (https URL or bare file name).
    #[error("artifact `{0}` has an invalid url")]
    Url(String),
    /// The SHA-256 is not 64 lower-case hex digits.
    #[error("artifact `{0}` has an invalid sha256")]
    Sha256(String),
    /// The size is zero.
    #[error("artifact `{0}` has a zero size")]
    Size(String),
}

/// Which manifest this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Scope {
    /// The release manifest: every component, https URLs.
    Release,
    /// The manifest of the Woven bundle inside the server packages: bare file names.
    WovenBundle,
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Release => "release",
            Self::WovenBundle => "woven-bundle",
        })
    }
}

/// Release channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Channel {
    /// The only channel.
    Stable,
}

/// A component that updates itself through the helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Component {
    /// The web server.
    Server,
    /// The host service.
    Woven,
    /// The privileged update helper, applied together with its component on package installs.
    UpdateHelper,
}

impl Component {
    const ALL: [Self; 3] = [Self::UpdateHelper, Self::Server, Self::Woven];

    /// The name used in artifact keys and records.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Woven => "woven",
            Self::UpdateHelper => "update-helper",
        }
    }
}

/// How a component was installed, which decides the artifact the helper applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InstallKind {
    /// Linux tarball and install script.
    Tarball,
    /// Debian package.
    Deb,
    /// RPM package.
    Rpm,
    /// Windows zip and install script.
    Zip,
    /// Windows NSIS installer.
    Nsis,
}

impl InstallKind {
    const ALL: [Self; 5] = [Self::Tarball, Self::Deb, Self::Rpm, Self::Zip, Self::Nsis];

    /// The name used in artifact keys and the helper's `install-kind` file.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tarball => "tarball",
            Self::Deb => "deb",
            Self::Rpm => "rpm",
            Self::Zip => "zip",
            Self::Nsis => "nsis",
        }
    }

    /// The kind named `text`.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == text)
    }

    fn is_windows(self) -> bool {
        matches!(self, Self::Zip | Self::Nsis)
    }
}

/// A release target triple.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Target {
    /// `x86_64-unknown-linux-musl`.
    X86_64LinuxMusl,
    /// `aarch64-unknown-linux-musl`.
    Aarch64LinuxMusl,
    /// `x86_64-pc-windows-msvc`.
    X86_64WindowsMsvc,
    /// `aarch64-pc-windows-msvc`.
    Aarch64WindowsMsvc,
}

impl Target {
    const ALL: [Self; 4] = [
        Self::X86_64LinuxMusl,
        Self::Aarch64LinuxMusl,
        Self::X86_64WindowsMsvc,
        Self::Aarch64WindowsMsvc,
    ];

    /// The target triple.
    pub fn triple(self) -> &'static str {
        match self {
            Self::X86_64LinuxMusl => "x86_64-unknown-linux-musl",
            Self::Aarch64LinuxMusl => "aarch64-unknown-linux-musl",
            Self::X86_64WindowsMsvc => "x86_64-pc-windows-msvc",
            Self::Aarch64WindowsMsvc => "aarch64-pc-windows-msvc",
        }
    }

    /// The release target named `triple`.
    pub fn from_triple(triple: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.triple() == triple)
    }

    fn is_windows(self) -> bool {
        matches!(self, Self::X86_64WindowsMsvc | Self::Aarch64WindowsMsvc)
    }
}

/// A key of the `artifacts` map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ArtifactKey {
    /// `<component>-<kind>-<target-triple>`: an update artifact.
    Package {
        /// Component.
        component: Component,
        /// Install kind.
        kind: InstallKind,
        /// Target.
        target: Target,
    },
    /// `install-sh`: the Linux install script (bundle only).
    InstallSh,
    /// `install-ps1`: the Windows install script (bundle only).
    InstallPs1,
    /// `verifier-<target-triple>`: the `gw-verify` checker (bundle only).
    Verifier(Target),
}

impl ArtifactKey {
    /// Parses a key; anything that is not one of the known forms is refused.
    pub fn parse(text: &str) -> Result<Self, SchemaError> {
        let unknown = || SchemaError::ArtifactKey(text.to_owned());
        match text {
            "install-sh" => return Ok(Self::InstallSh),
            "install-ps1" => return Ok(Self::InstallPs1),
            _ => {}
        }
        if let Some(triple) = text.strip_prefix("verifier-") {
            return Target::from_triple(triple)
                .map(Self::Verifier)
                .ok_or_else(unknown);
        }
        for component in Component::ALL {
            let Some(rest) = text
                .strip_prefix(component.as_str())
                .and_then(|r| r.strip_prefix('-'))
            else {
                continue;
            };
            let (kind, triple) = rest.split_once('-').ok_or_else(unknown)?;
            let kind = InstallKind::parse(kind).ok_or_else(unknown)?;
            let target = Target::from_triple(triple).ok_or_else(unknown)?;
            if kind.is_windows() != target.is_windows() {
                return Err(SchemaError::KindTarget(text.to_owned()));
            }
            return Ok(Self::Package {
                component,
                kind,
                target,
            });
        }
        Err(unknown())
    }

    fn allowed_in(self, scope: Scope) -> bool {
        match (scope, self) {
            (Scope::Release, Self::Package { .. }) => true,
            (Scope::Release, _) => false,
            (Scope::WovenBundle, Self::Package { component, .. }) => component != Component::Server,
            (Scope::WovenBundle, _) => true,
        }
    }
}

impl fmt::Display for ArtifactKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Package {
                component,
                kind,
                target,
            } => write!(
                f,
                "{}-{}-{}",
                component.as_str(),
                kind.as_str(),
                target.triple()
            ),
            Self::InstallSh => f.write_str("install-sh"),
            Self::InstallPs1 => f.write_str("install-ps1"),
            Self::Verifier(target) => write!(f, "verifier-{}", target.triple()),
        }
    }
}

/// One downloadable file and the size and hash it must have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    url: String,
    sha256: String,
    size: u64,
    file_name: String,
}

impl Artifact {
    /// An artifact checked against the rules of `scope`: an https URL for `release`, a bare
    /// file name for `woven-bundle`; `sha256` is 64 lower-case hex digits and `size` is not
    /// zero. `label` names the artifact in errors.
    pub fn new(
        scope: Scope,
        label: &str,
        url: &str,
        sha256: &str,
        size: u64,
    ) -> Result<Self, SchemaError> {
        let file_name = match scope {
            Scope::Release => https_file_name(url),
            Scope::WovenBundle => is_safe_file_name(url).then_some(url),
        }
        .ok_or_else(|| SchemaError::Url(label.to_owned()))?;
        if sha256.len() != 64
            || !sha256
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(SchemaError::Sha256(label.to_owned()));
        }
        if size == 0 {
            return Err(SchemaError::Size(label.to_owned()));
        }
        Ok(Self {
            url: url.to_owned(),
            file_name: file_name.to_owned(),
            sha256: sha256.to_owned(),
            size,
        })
    }

    /// The https URL (`release`) or the file name in the bundle dir (`woven-bundle`).
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Lower-case hex SHA-256 of the file.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// Exact size in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The validated file name (the last URL path segment), used when staging.
    pub fn file_name(&self) -> &str {
        &self.file_name
    }
}

/// A manifest that passed the schema check. Only [`crate::verify()`] hands one out, wrapped in
/// [`crate::Verified`], so its content is always signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    scope: Scope,
    channel: Channel,
    version: Version,
    released_at: Timestamp,
    min_version_allowed: Version,
    notes_url: Option<String>,
    artifacts: BTreeMap<ArtifactKey, Artifact>,
}

#[derive(Deserialize)]
struct RawManifest {
    schema: u32,
    product: String,
    scope: String,
    channel: String,
    version: String,
    released_at: String,
    min_version_allowed: String,
    #[serde(default)]
    notes_url: Option<String>,
    artifacts: BTreeMap<String, RawArtifact>,
}

#[derive(Deserialize)]
struct RawArtifact {
    url: String,
    sha256: String,
    size: u64,
}

impl Manifest {
    /// Parses and schema-checks manifest bytes. Unknown top-level fields are ignored so later
    /// schema 1 manifests can grow optional fields.
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, SchemaError> {
        let raw: RawManifest =
            serde_json::from_slice(bytes).map_err(|e| SchemaError::Json(e.to_string()))?;
        if raw.schema != SCHEMA {
            return Err(SchemaError::Schema(raw.schema));
        }
        if raw.product != PRODUCT {
            return Err(SchemaError::Product);
        }
        let scope = match raw.scope.as_str() {
            "release" => Scope::Release,
            "woven-bundle" => Scope::WovenBundle,
            _ => return Err(SchemaError::Scope),
        };
        let channel = match raw.channel.as_str() {
            "stable" => Channel::Stable,
            _ => return Err(SchemaError::Channel),
        };
        let version = parse_version(&raw.version, "version")?;
        let min_version_allowed = parse_version(&raw.min_version_allowed, "min_version_allowed")?;
        if min_version_allowed.cmp_precedence(&version).is_gt() {
            return Err(SchemaError::FloorAboveVersion);
        }
        let released_at: Timestamp = raw
            .released_at
            .parse()
            .map_err(|_| SchemaError::ReleasedAt)?;
        if let Some(url) = &raw.notes_url
            && https_file_name(url).is_none()
        {
            return Err(SchemaError::NotesUrl);
        }
        if raw.artifacts.is_empty() || raw.artifacts.len() > MAX_ARTIFACTS {
            return Err(SchemaError::ArtifactCount);
        }
        let mut artifacts = BTreeMap::new();
        for (key_text, entry) in raw.artifacts {
            let key = ArtifactKey::parse(&key_text)?;
            if !key.allowed_in(scope) {
                return Err(SchemaError::NotInScope(key_text, scope));
            }
            let artifact = Artifact::new(scope, &key_text, &entry.url, &entry.sha256, entry.size)?;
            artifacts.insert(key, artifact);
        }
        Ok(Self {
            scope,
            channel,
            version,
            released_at,
            min_version_allowed,
            notes_url: raw.notes_url,
            artifacts,
        })
    }

    /// Which manifest this is.
    pub fn scope(&self) -> Scope {
        self.scope
    }

    /// The release channel.
    pub fn channel(&self) -> Channel {
        self.channel
    }

    /// The release version the manifest describes.
    pub fn version(&self) -> &Version {
        &self.version
    }

    /// Release date; informational only, manifests never expire.
    pub fn released_at(&self) -> Timestamp {
        self.released_at
    }

    /// Lowest version this release still allows running (anti-rollback floor).
    pub fn min_version_allowed(&self) -> &Version {
        &self.min_version_allowed
    }

    /// Release notes link.
    pub fn notes_url(&self) -> Option<&str> {
        self.notes_url.as_deref()
    }

    /// The update artifact for `component` installed as `kind` on `target`. Install scripts
    /// and checker entries are never returned. The helper passes the kind from its root-owned
    /// `install-kind` file and its compiled target, never values from a request.
    pub fn artifact_for(
        &self,
        component: Component,
        kind: InstallKind,
        target: Target,
    ) -> Option<&Artifact> {
        self.artifacts.get(&ArtifactKey::Package {
            component,
            kind,
            target,
        })
    }

    /// Any entry by key, for serving bundle files such as the install scripts. Never use it
    /// to pick an update artifact; that is [`Self::artifact_for`].
    pub fn entry(&self, key: &ArtifactKey) -> Option<&Artifact> {
        self.artifacts.get(key)
    }

    /// Every entry.
    pub fn entries(&self) -> impl Iterator<Item = (&ArtifactKey, &Artifact)> {
        self.artifacts.iter()
    }
}

/// A semantic version without build metadata, which semver orders but precedence ignores.
fn parse_version(text: &str, field: &'static str) -> Result<Version, SchemaError> {
    let version = Version::parse(text).map_err(|_| SchemaError::Version(field))?;
    if !version.build.is_empty() {
        return Err(SchemaError::Version(field));
    }
    Ok(version)
}

/// The last path segment of a plain `https://host[:port]/path` URL: no credentials, query,
/// fragment, dot segments or characters outside a conservative set.
fn https_file_name(url: &str) -> Option<&str> {
    if url.len() > MAX_URL_LEN {
        return None;
    }
    let rest = url.strip_prefix("https://")?;
    let (authority, path) = rest.split_once('/')?;
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    let host_ok = !host.is_empty()
        && host.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        });
    let port_ok =
        port.is_none_or(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()));
    if !host_ok || !port_ok {
        return None;
    }
    let path_ok = path.split('/').all(|segment| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._~%+".contains(&b))
    });
    if !path_ok {
        return None;
    }
    let name = path.rsplit('/').next()?;
    is_safe_file_name(name).then_some(name)
}

/// A single file name safe on Linux and Windows: `[A-Za-z0-9._+-]`, not starting or ending
/// with a dot.
pub(crate) fn is_safe_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_FILE_NAME_LEN
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._+".contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "5f0c6a1e9b1a0e7f3d2c4b5a69788796a5b4c3d2e1f00112233445566778899a";

    fn manifest(scope: &str, artifacts: &[(&str, &str)]) -> String {
        let entries: Vec<String> = artifacts
            .iter()
            .map(|(key, url)| {
                format!(r#""{key}": {{"url": "{url}", "sha256": "{SHA}", "size": 10}}"#)
            })
            .collect();
        format!(
            r#"{{"schema": 1, "product": "gameweaver", "scope": "{scope}", "channel": "stable",
                "version": "1.3.0", "released_at": "2026-12-01T00:00:00Z",
                "min_version_allowed": "1.0.0", "artifacts": {{{}}}}}"#,
            entries.join(",")
        )
    }

    const DEB_URL: &str = "https://example.invalid/r/1.3.0/gameweaver-woven_1.3.0_amd64.deb";

    #[test]
    fn artifact_for_selects_by_component_kind_and_target() {
        let text = manifest(
            "release",
            &[("woven-deb-x86_64-unknown-linux-musl", DEB_URL)],
        );
        let m = Manifest::parse(text.as_bytes()).unwrap();
        let found = m
            .artifact_for(Component::Woven, InstallKind::Deb, Target::X86_64LinuxMusl)
            .unwrap();
        assert_eq!(found.file_name(), "gameweaver-woven_1.3.0_amd64.deb");
        assert!(
            m.artifact_for(Component::Woven, InstallKind::Rpm, Target::X86_64LinuxMusl)
                .is_none()
        );
        assert!(
            m.artifact_for(Component::Woven, InstallKind::Deb, Target::Aarch64LinuxMusl)
                .is_none()
        );
        assert!(
            m.artifact_for(Component::Server, InstallKind::Deb, Target::X86_64LinuxMusl)
                .is_none()
        );
    }

    #[test]
    fn keys_round_trip_and_unknown_keys_fail() {
        for key in [
            "server-tarball-x86_64-unknown-linux-musl",
            "update-helper-nsis-aarch64-pc-windows-msvc",
            "woven-zip-x86_64-pc-windows-msvc",
            "install-sh",
            "install-ps1",
            "verifier-aarch64-unknown-linux-musl",
        ] {
            assert_eq!(ArtifactKey::parse(key).unwrap().to_string(), key);
        }
        for key in [
            "woven-deb",
            "woven-deb-",
            "woven-msi-x86_64-unknown-linux-musl",
            "woven-deb-x86_64-unknown-linux-gnu",
            "agent-deb-x86_64-unknown-linux-musl",
            "verifier-",
            "verifier-sparc-unknown-linux",
            "install-bat",
            "Woven-deb-x86_64-unknown-linux-musl",
        ] {
            assert!(ArtifactKey::parse(key).is_err(), "{key}");
        }
        assert!(matches!(
            ArtifactKey::parse("woven-deb-x86_64-pc-windows-msvc"),
            Err(SchemaError::KindTarget(_))
        ));
        let text = manifest("release", &[("woven-deb-bogus", DEB_URL)]);
        assert!(matches!(
            Manifest::parse(text.as_bytes()),
            Err(SchemaError::ArtifactKey(_))
        ));
        let text = manifest(
            "woven-bundle",
            &[("verifier-mips-unknown-linux-musl", "gw-verify")],
        );
        assert!(matches!(
            Manifest::parse(text.as_bytes()),
            Err(SchemaError::ArtifactKey(_))
        ));
    }

    #[test]
    fn script_and_checker_entries_are_bundle_only_and_never_selected() {
        for key in [
            "install-sh",
            "install-ps1",
            "verifier-x86_64-unknown-linux-musl",
        ] {
            let text = manifest("release", &[(key, "https://example.invalid/r/f")]);
            assert!(
                matches!(
                    Manifest::parse(text.as_bytes()),
                    Err(SchemaError::NotInScope(..))
                ),
                "{key}"
            );
        }
        let text = manifest(
            "woven-bundle",
            &[
                ("install-sh", "install.sh"),
                ("install-ps1", "install.ps1"),
                ("verifier-x86_64-unknown-linux-musl", "gw-verify"),
                ("verifier-x86_64-pc-windows-msvc", "gw-verify.exe"),
            ],
        );
        let m = Manifest::parse(text.as_bytes()).unwrap();
        for component in Component::ALL {
            for kind in InstallKind::ALL {
                for target in Target::ALL {
                    assert!(m.artifact_for(component, kind, target).is_none());
                }
            }
        }
        assert_eq!(
            m.entry(&ArtifactKey::InstallSh).unwrap().file_name(),
            "install.sh"
        );
    }

    #[test]
    fn bundle_refuses_server_artifacts_and_urls() {
        let text = manifest(
            "woven-bundle",
            &[("server-tarball-x86_64-unknown-linux-musl", "s.tar.gz")],
        );
        assert!(matches!(
            Manifest::parse(text.as_bytes()),
            Err(SchemaError::NotInScope(..))
        ));
        let text = manifest(
            "woven-bundle",
            &[("woven-deb-x86_64-unknown-linux-musl", DEB_URL)],
        );
        assert!(matches!(
            Manifest::parse(text.as_bytes()),
            Err(SchemaError::Url(_))
        ));
        let text = manifest(
            "release",
            &[("woven-deb-x86_64-unknown-linux-musl", "w.deb")],
        );
        assert!(matches!(
            Manifest::parse(text.as_bytes()),
            Err(SchemaError::Url(_))
        ));
    }

    #[test]
    fn urls_and_file_names_are_strict() {
        for good in [
            "https://example.invalid/a/b.deb",
            "https://gitlab.example.invalid:8443/api/v4/projects/applications%2Fgameweaver/packages/generic/gameweaver/1.3.0/gw.tar.gz",
        ] {
            assert!(https_file_name(good).is_some(), "{good}");
        }
        for bad in [
            "http://example.invalid/a.deb",
            "https://example.invalid/",
            "https://example.invalid",
            "https://user@example.invalid/a.deb",
            "https://example.invalid/a.deb?x=1",
            "https://example.invalid/a.deb#f",
            "https://example.invalid/../a.deb",
            "https://example.invalid//a.deb",
            "https://Example.invalid/a.deb",
            "https://example.invalid:/a.deb",
            "https://example.invalid/a b.deb",
            "https://example.invalid/.hidden",
        ] {
            assert!(https_file_name(bad).is_none(), "{bad}");
        }
        for bad in ["", ".", "..", "a/b", "a\\b", "x.", ".x", "a:b"] {
            assert!(!is_safe_file_name(bad), "{bad}");
        }
    }

    #[test]
    fn github_release_urls_are_accepted_but_not_the_signed_storage_urls_behind_them() {
        const DOWNLOAD: &str = "https://github.com/rwobig93/Gameweaver/releases/download/v1.3.0/gameweaver-server-1.3.0-amd64.deb";
        const NOTES: &str = "https://github.com/rwobig93/Gameweaver/releases/tag/v1.3.0";
        let key = "server-deb-x86_64-unknown-linux-musl";
        let text = manifest("release", &[(key, DOWNLOAD)]).replacen(
            '{',
            &format!(r#"{{"notes_url": "{NOTES}","#),
            1,
        );
        let m = Manifest::parse(text.as_bytes()).unwrap();
        assert_eq!(m.notes_url(), Some(NOTES));
        let found = m
            .artifact_for(Component::Server, InstallKind::Deb, Target::X86_64LinuxMusl)
            .unwrap();
        assert_eq!(found.url(), DOWNLOAD);
        assert_eq!(found.file_name(), "gameweaver-server-1.3.0-amd64.deb");

        let storage =
            "https://release-assets.githubusercontent.com/github-production-release-asset/1/2?sp=r";
        let text = manifest("release", &[(key, storage)]);
        assert!(matches!(
            Manifest::parse(text.as_bytes()),
            Err(SchemaError::Url(_))
        ));
    }

    #[test]
    fn fields_are_validated() {
        let base = manifest(
            "release",
            &[("woven-deb-x86_64-unknown-linux-musl", DEB_URL)],
        );
        let cases = [
            (r#""schema": 1"#, r#""schema": 2"#),
            (r#""product": "gameweaver""#, r#""product": "other""#),
            (r#""scope": "release""#, r#""scope": "beta""#),
            (r#""channel": "stable""#, r#""channel": "nightly""#),
            (r#""version": "1.3.0""#, r#""version": "1.3""#),
            (r#""version": "1.3.0""#, r#""version": "1.3.0+build""#),
            (
                r#""min_version_allowed": "1.0.0""#,
                r#""min_version_allowed": "1.4.0""#,
            ),
            (
                r#""released_at": "2026-12-01T00:00:00Z""#,
                r#""released_at": "yesterday""#,
            ),
        ];
        for (from, to) in cases {
            let text = base.replace(from, to);
            assert_ne!(text, base);
            assert!(Manifest::parse(text.as_bytes()).is_err(), "{to}");
        }
        let empty = manifest("release", &[]);
        assert_eq!(
            Manifest::parse(empty.as_bytes()),
            Err(SchemaError::ArtifactCount)
        );
        let bad_sha = base.replace(SHA, &SHA.to_uppercase());
        assert!(matches!(
            Manifest::parse(bad_sha.as_bytes()),
            Err(SchemaError::Sha256(_))
        ));
        let zero = base.replace(r#""size": 10"#, r#""size": 0"#);
        assert!(matches!(
            Manifest::parse(zero.as_bytes()),
            Err(SchemaError::Size(_))
        ));
        let extra = base.replacen('{', r#"{"future_field": [1, 2],"#, 1);
        assert!(Manifest::parse(extra.as_bytes()).is_ok());
    }
}
