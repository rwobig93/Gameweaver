//! The component the helper serves, the request it reads from the spool, and the verification
//! that turns an apply request into staged, verified files.
//!
//! The service only asks: the component comes from the unit instance or the service
//! registration, the install kind from the root-owned `install-kind` file and the target from
//! the build. The request contributes the action, the version it expects, the spool file
//! names and the database snapshot; everything it names is re-verified here with the embedded
//! keys and the helper's own trust state.

use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gw_common::hash::{HashAlgorithm, digest_reader};
use gw_update::download::{DownloadLimits, VerifiedArtifact, stage_reader};
use gw_update::records::{HelperState, Record, UpdateAction, UpdateRequest};
use gw_update::verify::{MAX_MANIFEST_BYTES, MAX_SIGNATURE_BYTES};
use gw_update::{Component, InstallKind, Manifest, Purpose, Target, Verified, Version};

use crate::spool::{SpoolDir, SpoolError};

/// The two components that update through the helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HelperComponent {
    /// The web server, account `gameweaver`.
    Server,
    /// The host service, account `gameweaver-woven`.
    Woven,
}

impl HelperComponent {
    /// Parses `server` or `woven`; every other name (including `update-helper`) is refused.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "server" => Some(Self::Server),
            "woven" => Some(Self::Woven),
            _ => None,
        }
    }

    /// The name used in unit instances, paths and records.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Woven => "woven",
        }
    }

    /// The component to update.
    pub fn component(self) -> Component {
        match self {
            Self::Server => Component::Server,
            Self::Woven => Component::Woven,
        }
    }

    /// Which manifest scopes the component accepts.
    pub fn purpose(self) -> Purpose {
        match self {
            Self::Server => Purpose::ServerSelfUpdate,
            Self::Woven => Purpose::WovenUpdate,
        }
    }

    /// The Linux account the component runs as.
    pub fn account(self) -> &'static str {
        match self {
            Self::Server => "gameweaver",
            Self::Woven => "gameweaver-woven",
        }
    }

    /// The component's systemd unit.
    pub fn unit(self) -> &'static str {
        match self {
            Self::Server => "gameweaver-server.service",
            Self::Woven => "gameweaver-woven.service",
        }
    }

    /// The component's Windows service, whose service SID is granted the helper start.
    pub fn windows_service(self) -> &'static str {
        match self {
            Self::Server => "GameweaverServer",
            Self::Woven => "GameweaverWoven",
        }
    }

    /// The helper's own Windows service for this component.
    pub fn helper_service(self) -> &'static str {
        match self {
            Self::Server => "GameweaverUpdateServer",
            Self::Woven => "GameweaverUpdateWoven",
        }
    }

    /// The component binary's name without extension.
    pub fn binary(self) -> &'static str {
        match self {
            Self::Server => "gw-server",
            Self::Woven => "gw-woven",
        }
    }

    /// The deb and rpm package name.
    pub fn package(self) -> &'static str {
        match self {
            Self::Server => "gameweaver-server",
            Self::Woven => "gameweaver-woven",
        }
    }

    /// Directory name under `%ProgramFiles%\Gameweaver` and `%ProgramData%\Gameweaver`.
    pub fn windows_dir(self) -> &'static str {
        match self {
            Self::Server => "Server",
            Self::Woven => "Woven",
        }
    }

    /// How long the new or restored version has to confirm health: the server's
    /// `updates.health_timeout_secs` default, and six minutes for Woven (a 60 s stable
    /// connection after reconnect backoff).
    pub fn default_health_timeout(self) -> Duration {
        match self {
            Self::Server => Duration::from_secs(120),
            Self::Woven => Duration::from_secs(360),
        }
    }
}

impl fmt::Display for HelperComponent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The deb and rpm package of the helper itself.
pub const HELPER_PACKAGE: &str = "gameweaver-update-helper";

/// Shortest and longest health timeout a request may ask for.
pub const HEALTH_TIMEOUT_BOUNDS: (Duration, Duration) =
    (Duration::from_secs(30), Duration::from_mins(30));

/// Why the helper refused a request. Recorded as the attempt's reason and published.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Refusal(pub String);

impl Refusal {
    /// A refusal with `reason`.
    pub fn new(reason: impl Into<String>) -> Self {
        Self(reason.into())
    }
}

impl From<SpoolError> for Refusal {
    fn from(e: SpoolError) -> Self {
        Self(e.to_string())
    }
}

/// A request read from the spool, with the SHA-256 of its bytes (to skip a request that was
/// already handled) and the optional health timeout it asks for.
#[derive(Debug, Clone)]
pub struct LoadedRequest {
    /// The request.
    pub request: UpdateRequest,
    /// Lower-case hex SHA-256 of the request file.
    pub digest: String,
    /// Health timeout from the optional `health_timeout_secs` field, clamped.
    pub health_timeout: Option<Duration>,
}

/// Reads `update-request.json` from the spool. `None` when there is none. A request for the
/// other component is refused.
pub fn load(
    spool: &SpoolDir,
    component: HelperComponent,
) -> Result<Option<LoadedRequest>, Refusal> {
    let Some(file) = spool.open_untrusted(UpdateRequest::FILE_NAME)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take(gw_update::records::MAX_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Refusal::new(format!("reading the request failed: {e}")))?;
    let request = UpdateRequest::from_reader(bytes.as_slice())
        .map_err(|e| Refusal::new(format!("the request is invalid: {e}")))?;
    if request.component != component.component() {
        return Err(Refusal::new(format!(
            "the request is for {}, this helper updates {component}",
            request.component.as_str()
        )));
    }
    let (low, high) = HEALTH_TIMEOUT_BOUNDS;
    let health_timeout = request
        .health_timeout_secs
        .map(|s| Duration::from_secs(s).clamp(low, high));
    let digest = digest_reader(bytes.as_slice(), HashAlgorithm::Sha256)
        .map_err(|e| Refusal::new(e.to_string()))?
        .to_hex();
    Ok(Some(LoadedRequest {
        request,
        digest,
        health_timeout,
    }))
}

/// A staged file in the work dir whose SHA-256 matched the signed manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedFile {
    /// Path in the work dir.
    pub path: PathBuf,
    /// Lower-case hex SHA-256.
    pub sha256: String,
}

impl From<VerifiedArtifact> for StagedFile {
    fn from(a: VerifiedArtifact) -> Self {
        Self {
            path: a.path().to_path_buf(),
            sha256: a.sha256().to_owned(),
        }
    }
}

/// An apply request whose manifest, scope, versions, artifact key and artifact hashes all
/// verified. Only [`verify_apply`] creates one.
#[derive(Debug, Clone)]
pub struct ApplyPlan {
    /// Installed version.
    pub from: Version,
    /// Target version (the manifest's).
    pub to: Version,
    /// The component artifact.
    pub artifact: StagedFile,
    /// The `update-helper` package on deb and rpm installs.
    pub helper_package: Option<StagedFile>,
}

impl ApplyPlan {
    /// A plan for tests of the apply and rollback engine, which start after verification.
    #[cfg(test)]
    pub(crate) fn for_tests(
        from: Version,
        to: Version,
        artifact: StagedFile,
        helper_package: Option<StagedFile>,
    ) -> Self {
        Self {
            from,
            to,
            artifact,
            helper_package,
        }
    }
}

/// What verification needs from the helper.
pub struct VerifyInputs<'a> {
    /// The spool.
    pub spool: &'a SpoolDir,
    /// The fresh attempt dir in the work dir.
    pub attempt_dir: &'a Path,
    /// The component.
    pub component: HelperComponent,
    /// From the `install-kind` file.
    pub kind: InstallKind,
    /// From the build.
    pub target: Target,
    /// Installed version.
    pub installed: &'a Version,
    /// Largest artifact accepted.
    pub max_artifact_bytes: u64,
}

/// Copies the manifest and signature named by an apply request into the attempt dir and
/// verifies the copies: signature with an embedded key that is not revoked, schema, scope
/// for the component, replay against highest-seen, newer than installed, major jump and
/// floor (`verify`). A verified manifest raises highest-seen and floor for its signer in
/// `state` before anything else. Then the artifact `<component>-<kind>-<target>` (and on deb
/// and rpm `update-helper-<kind>-<target>`) is copied from the spool and hash-checked.
pub fn verify_apply(
    request: &UpdateRequest,
    inputs: &VerifyInputs<'_>,
    state: &mut HelperState,
) -> Result<ApplyPlan, Refusal> {
    if request.action != UpdateAction::Apply {
        return Err(Refusal::new("not an apply request"));
    }
    let (Some(manifest_name), Some(signature_name), Some(artifact_name)) =
        (&request.manifest, &request.signature, &request.artifact)
    else {
        return Err(Refusal::new(
            "an apply request names the artifact, manifest and signature",
        ));
    };
    let manifest_bytes = copy_small(
        inputs.spool,
        manifest_name,
        inputs.attempt_dir,
        "manifest.json",
        MAX_MANIFEST_BYTES,
    )?;
    let signature = copy_small(
        inputs.spool,
        signature_name,
        inputs.attempt_dir,
        "manifest.json.minisig2",
        MAX_SIGNATURE_BYTES,
    )?;
    let verified: Verified<Manifest> = gw_update::verify(
        &manifest_bytes,
        &signature,
        inputs.installed,
        &state.trust,
        inputs.component.purpose(),
    )
    .map_err(|e| Refusal::new(format!("the manifest was refused: {e}")))?;
    state.trust.record(&verified);
    let manifest = verified.get();
    let to = manifest.version().clone();
    if to.cmp_precedence(&request.to).is_ne() {
        return Err(Refusal::new(format!(
            "the request asks for {} but the manifest is for {to}",
            request.to
        )));
    }
    let limits = DownloadLimits {
        max_size: inputs.max_artifact_bytes,
    };
    let component = inputs.component.component();
    let artifact = manifest
        .artifact_for(component, inputs.kind, inputs.target)
        .ok_or_else(|| {
            Refusal::new(format!(
                "the manifest has no {}-{}-{} artifact",
                component.as_str(),
                inputs.kind.as_str(),
                inputs.target.triple()
            ))
        })?;
    let staged = stage_from_spool(
        inputs.spool,
        artifact_name,
        artifact,
        inputs.attempt_dir,
        limits,
    )?;
    let helper_package = if matches!(inputs.kind, InstallKind::Deb | InstallKind::Rpm) {
        let helper = manifest
            .artifact_for(Component::UpdateHelper, inputs.kind, inputs.target)
            .ok_or_else(|| {
                Refusal::new(format!(
                    "the manifest has no update-helper-{}-{} package",
                    inputs.kind.as_str(),
                    inputs.target.triple()
                ))
            })?;
        let name = helper.file_name().to_owned();
        if name == staged_name(&staged) {
            return Err(Refusal::new(
                "the helper package and the artifact have the same file name",
            ));
        }
        Some(stage_from_spool(inputs.spool, &name, helper, inputs.attempt_dir, limits)?.into())
    } else {
        None
    };
    Ok(ApplyPlan {
        from: inputs.installed.clone(),
        to,
        artifact: staged.into(),
        helper_package,
    })
}

fn staged_name(staged: &VerifiedArtifact) -> String {
    staged
        .path()
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

fn stage_from_spool(
    spool: &SpoolDir,
    name: &str,
    artifact: &gw_update::Artifact,
    dir: &Path,
    limits: DownloadLimits,
) -> Result<VerifiedArtifact, Refusal> {
    let file = spool
        .open_untrusted(name)?
        .ok_or_else(|| Refusal::new(format!("the spool has no {name}")))?;
    stage_reader(file, artifact, dir, limits)
        .map_err(|e| Refusal::new(format!("the artifact {name} was refused: {e}")))
}

/// Copies a small spool file into `dir/dest_name` (replacing it) and returns its bytes.
pub(crate) fn copy_small(
    spool: &SpoolDir,
    name: &str,
    dir: &Path,
    dest_name: &str,
    max: usize,
) -> Result<Vec<u8>, Refusal> {
    let file = spool
        .open_untrusted(name)?
        .ok_or_else(|| Refusal::new(format!("the spool has no {name}")))?;
    let mut bytes = Vec::new();
    file.take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Refusal::new(format!("reading {name} failed: {e}")))?;
    if bytes.len() > max {
        return Err(Refusal::new(format!("{name} is larger than allowed")));
    }
    fs::write(dir.join(dest_name), &bytes)
        .map_err(|e| Refusal::new(format!("copying {name} failed: {e}")))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_server_and_woven_are_components() {
        assert_eq!(
            HelperComponent::parse("server"),
            Some(HelperComponent::Server)
        );
        assert_eq!(
            HelperComponent::parse("woven"),
            Some(HelperComponent::Woven)
        );
        for name in [
            "update-helper",
            "Server",
            "other",
            "",
            "server.service",
            "woven ",
        ] {
            assert_eq!(HelperComponent::parse(name), None, "{name}");
        }
    }

    #[test]
    fn names_match_the_packaging() {
        let s = HelperComponent::Server;
        assert_eq!(
            (
                s.account(),
                s.unit(),
                s.helper_service(),
                s.windows_service()
            ),
            (
                "gameweaver",
                "gameweaver-server.service",
                "GameweaverUpdateServer",
                "GameweaverServer"
            )
        );
        let w = HelperComponent::Woven;
        assert_eq!(
            (
                w.account(),
                w.unit(),
                w.helper_service(),
                w.windows_service()
            ),
            (
                "gameweaver-woven",
                "gameweaver-woven.service",
                "GameweaverUpdateWoven",
                "GameweaverWoven"
            )
        );
    }
}
