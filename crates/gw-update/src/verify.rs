//! Signature and policy checks for manifests and key statements.
//!
//! Order: size limits, signature with an embedded key that is not revoked, schema, scope,
//! replay (highest seen), newer than installed, major-jump limit, floor. Manifests have no
//! expiry; `released_at` is informational.

use std::collections::BTreeSet;

use minisign_verify::{Error as MinisignError, Signature};
use semver::Version;

use crate::keys::{KeyError, KeyId, KeyRing, KeyStatement, signature_key_id};
use crate::manifest::{Manifest, PRODUCT, SCHEMA, SchemaError, Scope};
use crate::trust::TrustState;

/// Largest manifest or key statement accepted.
pub const MAX_MANIFEST_BYTES: usize = 1024 * 1024;
/// Largest detached signature accepted. An SLH-DSA `.minisig2` is about 10.6 KB.
pub const MAX_SIGNATURE_BYTES: usize = 16 * 1024;

/// A value whose signature and policy checks passed, with the key that signed it. Only this
/// crate creates one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified<T> {
    value: T,
    signer: KeyId,
}

impl<T> Verified<T> {
    /// The verified value.
    pub fn get(&self) -> &T {
        &self.value
    }

    /// The key ID that signed it.
    pub fn signer(&self) -> KeyId {
        self.signer
    }

    /// The value, dropping the proof.
    pub fn into_inner(self) -> T {
        self.value
    }
}

/// What the caller is verifying the manifest for, which decides the accepted scopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// The server updating itself: only `release` manifests.
    ServerSelfUpdate,
    /// A Woven update: `release` or `woven-bundle` manifests.
    WovenUpdate,
}

impl Purpose {
    fn accepts(self, scope: Scope) -> bool {
        match self {
            Self::ServerSelfUpdate => scope == Scope::Release,
            Self::WovenUpdate => true,
        }
    }
}

/// Why a signature was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SignatureError {
    /// The signature file is not a minisign signature.
    #[error("the signature file is malformed")]
    Malformed,
    /// Signed by a key this binary does not embed.
    #[error("the signature is from a key this build does not trust")]
    UnknownKey,
    /// Signed by a revoked key.
    #[error("the signature is from revoked key {0}")]
    Revoked(KeyId),
    /// The signature does not match the content.
    #[error("the signature does not match the file")]
    Invalid,
    /// The embedded keys could not be loaded.
    #[error(transparent)]
    Keys(#[from] KeyError),
}

/// Why a manifest or key statement was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VerifyError {
    /// The manifest or signature exceeds its size limit.
    #[error("the {0} is larger than allowed")]
    TooLarge(&'static str),
    /// Signature refused.
    #[error(transparent)]
    Signature(#[from] SignatureError),
    /// Schema check failed.
    #[error(transparent)]
    Schema(#[from] SchemaError),
    /// The manifest's scope is not accepted for this purpose.
    #[error("a {0} manifest cannot be used for this update")]
    Scope(Scope),
    /// Older than a version already seen: a replayed manifest.
    #[error("version {version} is older than {highest_seen}, which was already seen")]
    Replay {
        /// Manifest version.
        version: Version,
        /// Effective highest-seen version.
        highest_seen: Version,
    },
    /// Not newer than the installed version.
    #[error("version {version} is not newer than the installed {installed}")]
    NotNewer {
        /// Manifest version.
        version: Version,
        /// Installed version.
        installed: Version,
    },
    /// More than one major version above the installed one.
    #[error("version {version} is more than one major version above the installed {installed}")]
    MajorJump {
        /// Manifest version.
        version: Version,
        /// Installed version.
        installed: Version,
    },
    /// Below the effective anti-rollback floor.
    #[error("version {version} is below the minimum allowed {floor}")]
    BelowFloor {
        /// Manifest version.
        version: Version,
        /// Effective floor.
        floor: Version,
    },
    /// The bundle manifest is for another release.
    #[error("the bundle manifest is for {found}, expected {expected}")]
    WrongVersion {
        /// Expected version.
        expected: Version,
        /// Manifest version.
        found: Version,
    },
    /// The key statement is malformed or its signer has no authority over the key.
    #[error("the key statement is refused: {0}")]
    Statement(&'static str),
}

/// Verifies a manifest offered as an update to `installed`, against the embedded keys and
/// `trust`. On success the caller that owns the trust state records it with
/// [`TrustState::record`].
pub fn verify(
    manifest_bytes: &[u8],
    signature: &[u8],
    installed: &Version,
    trust: &TrustState,
    purpose: Purpose,
) -> Result<Verified<Manifest>, VerifyError> {
    let keys = KeyRing::embedded().map_err(SignatureError::from)?;
    verify_with(keys, manifest_bytes, signature, installed, trust, purpose)
}

pub(crate) fn verify_with(
    keys: &KeyRing,
    manifest_bytes: &[u8],
    signature: &[u8],
    installed: &Version,
    trust: &TrustState,
    purpose: Purpose,
) -> Result<Verified<Manifest>, VerifyError> {
    let signer =
        check_sizes_and_signature(keys, manifest_bytes, signature, trust.revoked_key_ids())?;
    let manifest = Manifest::parse(manifest_bytes)?;
    if !purpose.accepts(manifest.scope()) {
        return Err(VerifyError::Scope(manifest.scope()));
    }
    let version = manifest.version();
    if let Some(seen) = trust.effective_highest_seen()
        && version.cmp_precedence(seen).is_lt()
    {
        return Err(VerifyError::Replay {
            version: version.clone(),
            highest_seen: seen.clone(),
        });
    }
    if version.cmp_precedence(installed).is_le() {
        return Err(VerifyError::NotNewer {
            version: version.clone(),
            installed: installed.clone(),
        });
    }
    if version.major > installed.major.saturating_add(1) {
        return Err(VerifyError::MajorJump {
            version: version.clone(),
            installed: installed.clone(),
        });
    }
    // An installed version below a floor may always move up to an allowed version; only the
    // target is held to the floor.
    if let Some(floor) = trust.effective_floor()
        && version.cmp_precedence(floor).is_lt()
    {
        return Err(VerifyError::BelowFloor {
            version: version.clone(),
            floor: floor.clone(),
        });
    }
    Ok(Verified {
        value: manifest,
        signer,
    })
}

/// Checks only the signature (an embedded key that is not revoked), the schema and the scope
/// of a manifest, without any version policy, so an up-to-date server can still show the
/// latest release it saw. Never use the result to install anything; [`verify`] does that.
pub fn verify_for_display(
    manifest_bytes: &[u8],
    signature: &[u8],
    trust: &TrustState,
    purpose: Purpose,
) -> Result<Verified<Manifest>, VerifyError> {
    let keys = KeyRing::embedded().map_err(SignatureError::from)?;
    let signer =
        check_sizes_and_signature(keys, manifest_bytes, signature, trust.revoked_key_ids())?;
    let manifest = Manifest::parse(manifest_bytes)?;
    if !purpose.accepts(manifest.scope()) {
        return Err(VerifyError::Scope(manifest.scope()));
    }
    Ok(Verified {
        value: manifest,
        signer,
    })
}

/// Verifies the server's own Woven bundle manifest: an embedded key that is not revoked, the
/// schema, `woven-bundle` scope and exactly `expected_version`. Installed and highest-seen
/// checks do not apply because the bundle describes the server's own release.
pub fn verify_bundle(
    manifest_bytes: &[u8],
    signature: &[u8],
    expected_version: &Version,
    revoked_key_ids: &BTreeSet<KeyId>,
) -> Result<Verified<Manifest>, VerifyError> {
    let keys = KeyRing::embedded().map_err(SignatureError::from)?;
    let signer = check_sizes_and_signature(keys, manifest_bytes, signature, revoked_key_ids)?;
    let manifest = Manifest::parse(manifest_bytes)?;
    if manifest.scope() != Scope::WovenBundle {
        return Err(VerifyError::Scope(manifest.scope()));
    }
    if manifest.version() != expected_version {
        return Err(VerifyError::WrongVersion {
            expected: expected_version.clone(),
            found: manifest.version().clone(),
        });
    }
    Ok(Verified {
        value: manifest,
        signer,
    })
}

/// Verifies a signed `keys.json` statement. It is honoured when both keys are embedded, the
/// successor is not revoked and outranks the revoked key, and the signer is the revoked key
/// (planned retirement) or the successor (compromise recovery). Apply it with
/// [`TrustState::revoke`].
pub fn verify_key_statement(
    statement_bytes: &[u8],
    signature: &[u8],
    trust: &TrustState,
) -> Result<Verified<KeyStatement>, VerifyError> {
    let keys = KeyRing::embedded().map_err(SignatureError::from)?;
    let signer =
        check_sizes_and_signature(keys, statement_bytes, signature, trust.revoked_key_ids())?;
    let statement: KeyStatement =
        serde_json::from_slice(statement_bytes).map_err(|e| SchemaError::Json(e.to_string()))?;
    if statement.schema != SCHEMA {
        return Err(SchemaError::Schema(statement.schema).into());
    }
    if statement.product != PRODUCT {
        return Err(SchemaError::Product.into());
    }
    let revoked = keys
        .get(statement.revoke_key_id)
        .ok_or(VerifyError::Statement("the revoked key is not embedded"))?;
    let successor = keys
        .get(statement.successor_key_id)
        .ok_or(VerifyError::Statement("the successor key is not embedded"))?;
    if trust.is_revoked(successor.id()) {
        return Err(VerifyError::Statement("the successor key is revoked"));
    }
    if successor.slot() <= revoked.slot() {
        return Err(VerifyError::Statement(
            "the successor key does not outrank the revoked key",
        ));
    }
    if signer != revoked.id() && signer != successor.id() {
        return Err(VerifyError::Statement(
            "only the revoked key or its successor may sign the statement",
        ));
    }
    Ok(Verified {
        value: statement,
        signer,
    })
}

/// The embedded key that signed `content`, refusing revoked keys. Exposed so the standalone
/// `gw-verify` checker can be tested for agreement; update paths use [`verify`].
pub fn signer_of(
    content: &[u8],
    signature: &[u8],
    revoked_key_ids: &BTreeSet<KeyId>,
) -> Result<KeyId, VerifyError> {
    let keys = KeyRing::embedded().map_err(SignatureError::from)?;
    check_sizes_and_signature(keys, content, signature, revoked_key_ids)
}

fn check_sizes_and_signature(
    keys: &KeyRing,
    content: &[u8],
    signature: &[u8],
    revoked: &BTreeSet<KeyId>,
) -> Result<KeyId, VerifyError> {
    if content.len() > MAX_MANIFEST_BYTES {
        return Err(VerifyError::TooLarge("manifest"));
    }
    if signature.len() > MAX_SIGNATURE_BYTES {
        return Err(VerifyError::TooLarge("signature"));
    }
    Ok(check_signature(keys, content, signature, revoked)?)
}

fn check_signature(
    keys: &KeyRing,
    content: &[u8],
    signature: &[u8],
    revoked: &BTreeSet<KeyId>,
) -> Result<KeyId, SignatureError> {
    let text = std::str::from_utf8(signature).map_err(|_| SignatureError::Malformed)?;
    let parsed = Signature::decode(text.trim_start()).map_err(|_| SignatureError::Malformed)?;
    let id = signature_key_id(text.trim_start()).ok_or(SignatureError::Malformed)?;
    if revoked.contains(&id) {
        return Err(SignatureError::Revoked(id));
    }
    let key = keys.get(id).ok_or(SignatureError::UnknownKey)?;
    match key.public_key().verify(content, &parsed, false) {
        Ok(()) => Ok(id),
        Err(MinisignError::InvalidSignature | MinisignError::UnexpectedAlgorithm) => {
            Err(SignatureError::Invalid)
        }
        Err(MinisignError::UnexpectedKeyId) => Err(SignatureError::UnknownKey),
        Err(_) => Err(SignatureError::Malformed),
    }
}
