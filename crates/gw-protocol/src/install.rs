//! What Woven needs to install or update a manual (non-Steam) game server.
//!
//! The server builds a [`ManualInstallPlan`] when it queues a `server_install` or
//! `server_update` of a manual game and sends it inside the command: the file to download and
//! its hash, how to place it, the recorded license acceptance, first-run discovery and the
//! resolved game definition. Steam games carry no plan; Woven fetches their source separately.
//!
//! Both ends check the plan with [`Validate`]: hashes are hex digests of the stated algorithm,
//! sizes are bounded, vendor URLs are `https` on a listed host, and target paths are relative
//! and stay out of Woven's reserved directory. Woven confines every path again when it writes.

use gw_common::paths::validate_relative;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::limits::{
    self, MAX_DEFINITION_BYTES, MAX_URL_BYTES, Validate, ValidationError, ValidationResult,
};

/// Directory inside a server directory that Woven keeps for itself; nothing is installed there.
pub const RESERVED_DIR: &str = ".gameweaver";
/// Largest artifact a plan may allow, in bytes.
pub const MAX_ARTIFACT_BYTES: u64 = 64 * 1024 * 1024 * 1024;
/// Seconds the first-run discovery waits when the plan does not say.
pub const DEFAULT_DISCOVERY_SECS: u32 = 20;
/// Longest discovery delay a plan may ask for.
pub const MAX_DISCOVERY_SECS: u32 = 600;
/// Most hosts a vendor download may touch.
pub const MAX_DOWNLOAD_HOSTS: usize = 16;
/// Most leading path components an archive layout may drop.
pub const MAX_STRIP_COMPONENTS: u32 = 16;
/// Longest host name, in bytes.
const MAX_HOST_BYTES: usize = 253;

/// Digest algorithm of an artifact hash.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HashKind {
    /// SHA-256; the only algorithm for files from the server.
    #[default]
    Sha256,
    /// SHA-1, for vendors that publish nothing stronger.
    Sha1,
}

impl HashKind {
    /// Length of the digest in hex characters.
    pub const fn hex_len(self) -> usize {
        match self {
            Self::Sha256 => 64,
            Self::Sha1 => 40,
        }
    }
}

/// Where the artifact comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ArtifactSource {
    /// A file uploaded to the server (`GET /woven/v1/files/{file_id}` over mTLS).
    ServerFile {
        /// The file.
        file_id: Uuid,
    },
    /// A direct vendor download. The URL must be `https` and its host (and the host of every
    /// redirect) must be in `allowed_hosts`.
    Vendor {
        /// The download URL.
        url: String,
        /// Hosts the download may touch, from the game's `allowed_download_hosts`: a host name
        /// or `*.domain`.
        allowed_hosts: Vec<String>,
    },
}

/// The artifact and the hash it must have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    /// Where to get it.
    pub source: ArtifactSource,
    /// Algorithm of `hash`.
    #[serde(default)]
    pub hash_kind: HashKind,
    /// Expected digest, hex.
    pub hash: String,
    /// Largest download accepted, in bytes.
    pub max_bytes: u64,
}

/// How the verified artifact becomes server files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Layout {
    /// A single file (a server jar), placed at `path` relative to the server directory.
    Binary {
        /// Target path.
        path: String,
    },
    /// A zip, tar, tar.gz or tar.xz archive extracted into the server directory.
    Archive {
        /// Leading path components dropped from every entry.
        #[serde(default)]
        strip_components: u32,
        /// Cap on the extracted size in bytes; defaults to ten times the download cap.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_extracted_bytes: Option<u64>,
    },
}

/// A recorded acceptance of a game's license terms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Acceptance {
    /// Who accepted (account id).
    pub by: String,
    /// When, as the server recorded it.
    pub at: String,
}

/// First-run discovery settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoverySpec {
    /// Run the discovery.
    #[serde(default)]
    pub enabled: bool,
    /// Seconds to wait for readiness before stopping the server.
    #[serde(default = "default_delay")]
    pub delay_secs: u32,
    /// Stop the server when discovery is done.
    #[serde(default = "default_true")]
    pub stop_after: bool,
}

const fn default_delay() -> u32 {
    DEFAULT_DISCOVERY_SECS
}

const fn default_true() -> bool {
    true
}

/// The install plan of a manual game, carried by `server_install` and `server_update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualInstallPlan {
    /// The version being installed; reported as the build version.
    pub version: String,
    /// What to download.
    pub artifact: Artifact,
    /// How to place it.
    pub layout: Layout,
    /// The game has a license the user must accept (an EULA) before the install.
    #[serde(default)]
    pub requires_acceptance: bool,
    /// The recorded acceptance, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<Acceptance>,
    /// First-run discovery; absent when the server should not run during the install.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery: Option<DiscoverySpec>,
    /// Stop the server through the runtime when it runs. Without it a running server refuses
    /// the install.
    #[serde(default)]
    pub stop_first: bool,
    /// The resolved game definition the server launches with, stored with the server.
    pub definition: serde_json::Value,
}

/// Checks a hex digest of `kind`.
pub fn check_hash(kind: HashKind, hash: &str) -> ValidationResult {
    if hash.len() != kind.hex_len() || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ValidationError::new(
            "artifact.hash",
            "not a hex digest of the stated algorithm",
        ));
    }
    Ok(())
}

/// Checks an allowed download host: a lower-case host name or `*.domain`, without a scheme,
/// port or path.
pub fn check_host(host: &str) -> ValidationResult {
    let bad = || {
        Err(ValidationError::new(
            "allowed_hosts",
            "a lower-case host name or *.domain",
        ))
    };
    let name = host.strip_prefix("*.").unwrap_or(host);
    if name.is_empty() || name.len() > MAX_HOST_BYTES || !name.contains('.') {
        return bad();
    }
    // A numeric top label is an address, not a name: downloads go to named vendor hosts only.
    if name
        .rsplit('.')
        .next()
        .is_some_and(|top| top.bytes().all(|b| b.is_ascii_digit()))
    {
        return bad();
    }
    for label in name.split('.') {
        let ok = !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !ok {
            return bad();
        }
    }
    Ok(())
}

/// Whether `host` (lower case) is named by `entry` (a host or `*.domain`).
fn host_matches(entry: &str, host: &str) -> bool {
    match entry.strip_prefix("*.") {
        Some(suffix) => host
            .strip_suffix(suffix)
            .is_some_and(|rest| rest.len() > 1 && rest.ends_with('.')),
        None => entry == host,
    }
}

/// The host of an `https` URL, lower case; `None` when the URL is not `https`, carries
/// credentials or has no host.
fn https_host(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = match authority.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => host,
        Some(_) => return None,
        None => authority,
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

impl Validate for ArtifactSource {
    fn validate(&self) -> ValidationResult {
        let Self::Vendor { url, allowed_hosts } = self else {
            return Ok(());
        };
        limits::non_empty("artifact.url", url, MAX_URL_BYTES)?;
        if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(ValidationError::new(
                "artifact.url",
                "control or space character",
            ));
        }
        if allowed_hosts.is_empty() || allowed_hosts.len() > MAX_DOWNLOAD_HOSTS {
            return Err(ValidationError::new(
                "allowed_hosts",
                "between 1 and 16 hosts",
            ));
        }
        allowed_hosts.iter().try_for_each(|h| check_host(h))?;
        let host = https_host(url).ok_or_else(|| {
            ValidationError::new(
                "artifact.url",
                "must be an https URL with a host and no credentials",
            )
        })?;
        if !allowed_hosts.iter().any(|entry| host_matches(entry, &host)) {
            return Err(ValidationError::new(
                "artifact.url",
                "its host is not in allowed_hosts",
            ));
        }
        Ok(())
    }
}

impl Validate for Artifact {
    fn validate(&self) -> ValidationResult {
        if self.max_bytes == 0 || self.max_bytes > MAX_ARTIFACT_BYTES {
            return Err(ValidationError::new("artifact.max_bytes", "out of range"));
        }
        if matches!(self.source, ArtifactSource::ServerFile { .. })
            && self.hash_kind != HashKind::Sha256
        {
            return Err(ValidationError::new(
                "artifact.hash_kind",
                "files from the server are verified with SHA-256",
            ));
        }
        check_hash(self.hash_kind, &self.hash)?;
        self.source.validate()
    }
}

impl Validate for Layout {
    fn validate(&self) -> ValidationResult {
        match self {
            Self::Binary { path } => {
                let path = validate_relative(path).map_err(|_| {
                    ValidationError::new("layout.path", "not a confined relative path")
                })?;
                let first = path.split('/').next().unwrap_or_default();
                if first.eq_ignore_ascii_case(RESERVED_DIR) {
                    return Err(ValidationError::new(
                        "layout.path",
                        "inside Woven's reserved directory",
                    ));
                }
                Ok(())
            }
            Self::Archive {
                strip_components,
                max_extracted_bytes,
            } => {
                if *strip_components > MAX_STRIP_COMPONENTS {
                    return Err(ValidationError::new("layout.strip_components", "too many"));
                }
                if *max_extracted_bytes == Some(0) {
                    return Err(ValidationError::new(
                        "layout.max_extracted_bytes",
                        "must not be zero",
                    ));
                }
                Ok(())
            }
        }
    }
}

impl Validate for ManualInstallPlan {
    fn validate(&self) -> ValidationResult {
        limits::name("version", &self.version)?;
        self.artifact.validate()?;
        self.layout.validate()?;
        if let Some(acceptance) = &self.acceptance {
            limits::name("acceptance.by", &acceptance.by)?;
            limits::name("acceptance.at", &acceptance.at)?;
        }
        if let Some(discovery) = &self.discovery
            && (discovery.delay_secs == 0 || discovery.delay_secs > MAX_DISCOVERY_SECS)
        {
            return Err(ValidationError::new("discovery.delay_secs", "out of range"));
        }
        validate_definition(&self.definition)
    }
}

/// Check the size of a resolved game definition. Its content is checked by who uses it.
pub(crate) fn validate_definition(definition: &serde_json::Value) -> ValidationResult {
    if !definition.is_object() {
        return Err(ValidationError::new("definition", "not a JSON object"));
    }
    let len = serde_json::to_vec(definition).map_or(usize::MAX, |b| b.len());
    limits::count("definition", len, MAX_DEFINITION_BYTES)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn plan() -> ManualInstallPlan {
        ManualInstallPlan {
            version: "1.21.4".into(),
            artifact: Artifact {
                source: ArtifactSource::ServerFile {
                    file_id: Uuid::nil(),
                },
                hash_kind: HashKind::Sha256,
                hash: "ab".repeat(32),
                max_bytes: 1024,
            },
            layout: Layout::Binary {
                path: "server.jar".into(),
            },
            requires_acceptance: true,
            acceptance: Some(Acceptance {
                by: "account".into(),
                at: "2026-01-01T00:00:00.000Z".into(),
            }),
            discovery: None,
            stop_first: true,
            definition: serde_json::json!({ "schema_version": 1 }),
        }
    }

    /// A change to a valid plan.
    type Edit = Box<dyn Fn(&mut ManualInstallPlan)>;

    fn vendor(url: &str, hosts: &[&str]) -> ManualInstallPlan {
        let mut plan = plan();
        plan.artifact.source = ArtifactSource::Vendor {
            url: url.into(),
            allowed_hosts: hosts.iter().map(|h| (*h).to_owned()).collect(),
        };
        plan.artifact.hash_kind = HashKind::Sha1;
        plan.artifact.hash = "cd".repeat(20);
        plan
    }

    #[test]
    fn a_complete_plan_round_trips() {
        let plan = plan();
        plan.validate().unwrap();
        let json = serde_json::to_string(&plan).unwrap();
        let back: ManualInstallPlan = serde_json::from_str(&json).unwrap();
        assert_eq!(back, plan);
        vendor("https://data.example.com/v1/server.jar", &["*.example.com"])
            .validate()
            .unwrap();
        vendor("https://example.org:443/a", &["example.org"])
            .validate()
            .unwrap();
    }

    #[test]
    fn hostile_plans_are_refused() {
        let mutate = |edit: &dyn Fn(&mut ManualInstallPlan)| {
            let mut plan = plan();
            edit(&mut plan);
            plan.validate()
        };
        let bad: Vec<(&str, Edit)> = vec![
            ("short hash", Box::new(|p| p.artifact.hash = "ab".into())),
            (
                "non-hex hash",
                Box::new(|p| p.artifact.hash = "zz".repeat(32)),
            ),
            (
                "sha1 for a server file",
                Box::new(|p| {
                    p.artifact.hash_kind = HashKind::Sha1;
                    p.artifact.hash = "ab".repeat(20);
                }),
            ),
            ("no size", Box::new(|p| p.artifact.max_bytes = 0)),
            (
                "huge size",
                Box::new(|p| p.artifact.max_bytes = MAX_ARTIFACT_BYTES + 1),
            ),
            ("empty version", Box::new(|p| p.version.clear())),
            (
                "version line break",
                Box::new(|p| p.version = "1\n2".into()),
            ),
            (
                "absolute path",
                Box::new(|p| {
                    p.layout = Layout::Binary {
                        path: "/etc/x".into(),
                    }
                }),
            ),
            (
                "parent path",
                Box::new(|p| {
                    p.layout = Layout::Binary {
                        path: "../x".into(),
                    }
                }),
            ),
            (
                "drive path",
                Box::new(|p| {
                    p.layout = Layout::Binary {
                        path: "C:\\x".into(),
                    }
                }),
            ),
            (
                "reserved path",
                Box::new(|p| {
                    p.layout = Layout::Binary {
                        path: ".GameWeaver/previous/x".into(),
                    };
                }),
            ),
            (
                "strip too many",
                Box::new(|p| {
                    p.layout = Layout::Archive {
                        strip_components: MAX_STRIP_COMPONENTS + 1,
                        max_extracted_bytes: None,
                    };
                }),
            ),
            (
                "zero extract cap",
                Box::new(|p| {
                    p.layout = Layout::Archive {
                        strip_components: 0,
                        max_extracted_bytes: Some(0),
                    };
                }),
            ),
            (
                "empty acceptance",
                Box::new(|p| {
                    p.acceptance = Some(Acceptance {
                        by: String::new(),
                        at: "x".into(),
                    });
                }),
            ),
            (
                "discovery delay",
                Box::new(|p| {
                    p.discovery = Some(DiscoverySpec {
                        enabled: true,
                        delay_secs: MAX_DISCOVERY_SECS + 1,
                        stop_after: true,
                    });
                }),
            ),
            (
                "array definition",
                Box::new(|p| p.definition = serde_json::json!([])),
            ),
            (
                "huge definition",
                Box::new(|p| {
                    p.definition = serde_json::json!({ "x": "y".repeat(MAX_DEFINITION_BYTES) });
                }),
            ),
        ];
        for (name, edit) in &bad {
            assert!(mutate(edit.as_ref()).is_err(), "{name}");
        }
        for (url, hosts) in [
            ("http://data.example.com/a", &["data.example.com"][..]),
            ("https://evil.example.net/a", &["data.example.com"][..]),
            ("https://user@data.example.com/a", &["data.example.com"][..]),
            ("https://data.example.com:x/a", &["data.example.com"][..]),
            ("https://data.example.com/a b", &["data.example.com"][..]),
            ("https://example.com/a", &["*.example.com"][..]),
            ("https://data.example.com/a", &[][..]),
            ("https://data.example.com/a", &["Data.Example.com"][..]),
            (
                "https://data.example.com/a",
                &["https://data.example.com"][..],
            ),
            ("https://10.0.0.1/a", &["10"][..]),
            ("https://10.0.0.1/a", &["10.0.0.1"][..]),
            ("https://data.example.com/a", &["*.0.0.1"][..]),
        ] {
            assert!(vendor(url, hosts).validate().is_err(), "{url} {hosts:?}");
        }
    }

    #[test]
    fn unknown_layout_and_source_types_do_not_parse() {
        assert!(serde_json::from_str::<Layout>(r#"{"type":"script","path":"x"}"#).is_err());
        assert!(
            serde_json::from_str::<ArtifactSource>(r#"{"type":"server_file","file_id":"x"}"#)
                .is_err()
        );
    }
}
