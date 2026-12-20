//! The anti-rollback trust state.
//!
//! Only the privileged update helper persists the authoritative copy, in its root- or
//! SYSTEM-only work dir. The service and Woven build a read-only copy from the helper's
//! published status for their own pre-checks; a compromised service can rewrite its copy,
//! which can only make its own pre-checks wrong, because the helper re-checks against its own.
//!
//! Highest-seen versions and floors are kept per signer key, so revoking a stolen key drops
//! everything it recorded and values it pushed up cannot lock out later releases.

use std::collections::{BTreeMap, BTreeSet};

use semver::Version;
use serde::{Deserialize, Serialize};

use crate::keys::{KeyId, KeyStatement};
use crate::manifest::Manifest;
use crate::verify::Verified;

/// Highest versions and floors seen per signer, revoked keys and failed versions.
///
/// Fields only grow; unknown fields from newer releases are ignored on read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustState {
    #[serde(default)]
    highest_seen: BTreeMap<KeyId, Version>,
    #[serde(default)]
    highest_floor: BTreeMap<KeyId, Version>,
    #[serde(default)]
    revoked_key_ids: BTreeSet<KeyId>,
    #[serde(default)]
    failed_versions: BTreeSet<Version>,
}

impl TrustState {
    /// Records a manifest that fully verified: raises its signer's highest-seen version and
    /// floor. Taking [`Verified`] means nothing unverified can move the state.
    pub fn record(&mut self, manifest: &Verified<Manifest>) {
        let signer = manifest.signer();
        if self.revoked_key_ids.contains(&signer) {
            return;
        }
        let m = manifest.get();
        raise(&mut self.highest_seen, signer, m.version());
        raise(&mut self.highest_floor, signer, m.min_version_allowed());
    }

    /// Honours a verified key statement: the key is revoked and every value recorded from
    /// manifests it signed is dropped.
    pub fn revoke(&mut self, statement: &Verified<KeyStatement>) {
        let revoked = statement.get().revoke_key_id;
        self.revoked_key_ids.insert(revoked);
        self.highest_seen.remove(&revoked);
        self.highest_floor.remove(&revoked);
    }

    /// Marks `version` as failed (its update rolled back or failed to apply).
    pub fn record_failed(&mut self, version: Version) {
        self.failed_versions.insert(version);
    }

    /// Whether `version` failed before.
    pub fn is_failed(&self, version: &Version) -> bool {
        self.failed_versions.contains(version)
    }

    /// The highest manifest version seen from any key that is not revoked.
    pub fn effective_highest_seen(&self) -> Option<&Version> {
        self.effective(&self.highest_seen)
    }

    /// The highest `min_version_allowed` seen from any key that is not revoked.
    pub fn effective_floor(&self) -> Option<&Version> {
        self.effective(&self.highest_floor)
    }

    fn effective<'a>(&self, map: &'a BTreeMap<KeyId, Version>) -> Option<&'a Version> {
        map.iter()
            .filter(|(id, _)| !self.revoked_key_ids.contains(id))
            .map(|(_, v)| v)
            .max_by(|a, b| a.cmp_precedence(b))
    }

    /// Whether `key` is revoked.
    pub fn is_revoked(&self, key: KeyId) -> bool {
        self.revoked_key_ids.contains(&key)
    }

    /// Revoked key IDs.
    pub fn revoked_key_ids(&self) -> &BTreeSet<KeyId> {
        &self.revoked_key_ids
    }

    /// Highest version seen per signer, revoked signers included.
    pub fn highest_seen(&self) -> &BTreeMap<KeyId, Version> {
        &self.highest_seen
    }

    /// Highest floor seen per signer, revoked signers included.
    pub fn highest_floor(&self) -> &BTreeMap<KeyId, Version> {
        &self.highest_floor
    }

    /// Versions that failed.
    pub fn failed_versions(&self) -> &BTreeSet<Version> {
        &self.failed_versions
    }
}

fn raise(map: &mut BTreeMap<KeyId, Version>, key: KeyId, version: &Version) {
    match map.get(&key) {
        Some(current) if current.cmp_precedence(version).is_ge() => {}
        _ => {
            map.insert(key, version.clone());
        }
    }
}

/// Whether the helper may roll back to `target`: it must be at or above the highest floor
/// seen from keys that are not revoked.
pub fn rollback_allowed(target: &Version, trust: &TrustState) -> bool {
    trust
        .effective_floor()
        .is_none_or(|floor| target.cmp_precedence(floor).is_ge())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn id(text: &str) -> KeyId {
        text.parse().unwrap()
    }

    #[test]
    fn effective_values_skip_revoked_keys() {
        let (a, b) = (id("00000000000000AA"), id("00000000000000BB"));
        let mut trust = TrustState::default();
        trust.highest_seen.insert(a, v("2.5.0"));
        trust.highest_seen.insert(b, v("1.4.0"));
        trust.highest_floor.insert(a, v("2.0.0"));
        trust.highest_floor.insert(b, v("1.1.0"));
        assert_eq!(trust.effective_highest_seen(), Some(&v("2.5.0")));
        assert!(!rollback_allowed(&v("1.9.0"), &trust));
        trust.revoked_key_ids.insert(a);
        assert_eq!(trust.effective_highest_seen(), Some(&v("1.4.0")));
        assert_eq!(trust.effective_floor(), Some(&v("1.1.0")));
        assert!(rollback_allowed(&v("1.9.0"), &trust));
        assert!(!rollback_allowed(&v("1.0.9"), &trust));
    }

    #[test]
    fn empty_state_allows_rollback_and_reads_forward() {
        assert!(rollback_allowed(&v("0.1.0"), &TrustState::default()));
        let json = r#"{"highest_seen": {"00000000000000AA": "1.2.0"}, "added_in_v9": true}"#;
        let trust: TrustState = serde_json::from_str(json).unwrap();
        assert_eq!(trust.effective_highest_seen(), Some(&v("1.2.0")));
        assert_eq!(trust.failed_versions().len(), 0);
    }

    #[test]
    fn raise_only_moves_up() {
        let mut map = BTreeMap::new();
        let a = id("00000000000000AA");
        raise(&mut map, a, &v("1.2.0"));
        raise(&mut map, a, &v("1.1.0"));
        raise(&mut map, a, &v("1.2.0-rc.1"));
        assert_eq!(map[&a], v("1.2.0"));
        raise(&mut map, a, &v("1.3.0"));
        assert_eq!(map[&a], v("1.3.0"));
    }
}
