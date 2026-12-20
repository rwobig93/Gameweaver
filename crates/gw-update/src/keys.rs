//! Release signing keys embedded at build time, key IDs and key rotation statements.
//!
//! Every binary embeds two minisign public keys: the current release key and the next key,
//! which is generated offline and never stored in CI. Both files must exist at build time,
//! so a build without the next key fails to compile. The `test-keys` feature swaps in the
//! test-only keys of `tests/fixtures/keys`; release builds never enable it.

use std::fmt;
use std::str::FromStr;
use std::sync::OnceLock;

use jiff::Timestamp;
use minisign_verify::PublicKey;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

const RELEASE_CURRENT: &str = include_str!("../../../keys/release-signing.pub");
const RELEASE_NEXT: &str = include_str!("../../../keys/release-signing-next.pub");
#[cfg(any(test, feature = "test-keys"))]
const TEST_CURRENT: &str = include_str!("../tests/fixtures/keys/test-current.pub");
#[cfg(any(test, feature = "test-keys"))]
const TEST_NEXT: &str = include_str!("../tests/fixtures/keys/test-next.pub");

/// Why a key, key ID or signature header could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    /// A public key file is not a minisign public key.
    #[error("the {0} release key is not a minisign public key")]
    MalformedKey(KeySlot),
    /// The current and next keys have the same key ID.
    #[error("the current and next release keys have the same key ID")]
    DuplicateKeyId,
    /// A key ID is not 16 hex digits.
    #[error("a key ID is 16 hex digits")]
    MalformedKeyId,
}

/// A minisign key ID, shown as 16 upper-case hex digits like minisign does.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct KeyId(u64);

impl KeyId {
    /// The key ID stored little-endian in minisign keys and signatures.
    pub fn from_le_bytes(bytes: [u8; 8]) -> Self {
        Self(u64::from_le_bytes(bytes))
    }
}

impl fmt::Display for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016X}", self.0)
    }
}

impl fmt::Debug for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KeyId({self})")
    }
}

impl FromStr for KeyId {
    type Err = KeyError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.len() != 16 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(KeyError::MalformedKeyId);
        }
        u64::from_str_radix(text, 16)
            .map(Self)
            .map_err(|_| KeyError::MalformedKeyId)
    }
}

impl Serialize for KeyId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for KeyId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// The slot a key is embedded in. A later slot outranks an earlier one: only it may revoke
/// the earlier key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum KeySlot {
    /// The key current releases are signed with.
    Current,
    /// The replacement key, kept offline until the current key is retired or revoked.
    Next,
}

impl fmt::Display for KeySlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Current => "current",
            Self::Next => "next",
        })
    }
}

/// One embedded release key.
#[derive(Debug, Clone)]
pub struct ReleaseKey {
    slot: KeySlot,
    id: KeyId,
    key: PublicKey,
}

impl ReleaseKey {
    /// Reads a minisign `.pub` file (untrusted comment line, then the base64 key line).
    pub fn parse(slot: KeySlot, file: &str) -> Result<Self, KeyError> {
        let line = file
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("untrusted comment:"))
            .ok_or(KeyError::MalformedKey(slot))?;
        let key = PublicKey::from_base64(line).map_err(|_| KeyError::MalformedKey(slot))?;
        let id = key_id_of_base64(line).ok_or(KeyError::MalformedKey(slot))?;
        Ok(Self { slot, id, key })
    }

    /// The slot the key is embedded in.
    pub fn slot(&self) -> KeySlot {
        self.slot
    }

    /// The key ID.
    pub fn id(&self) -> KeyId {
        self.id
    }

    pub(crate) fn public_key(&self) -> &PublicKey {
        &self.key
    }
}

/// The embedded keys, current first.
#[derive(Debug, Clone)]
pub struct KeyRing {
    keys: [ReleaseKey; 2],
}

static EMBEDDED: OnceLock<Result<KeyRing, KeyError>> = OnceLock::new();

impl KeyRing {
    /// The keys this binary trusts: the release keys, or the test keys with `test-keys`.
    pub fn embedded() -> Result<&'static Self, KeyError> {
        EMBEDDED
            .get_or_init(Self::load_embedded)
            .as_ref()
            .map_err(Clone::clone)
    }

    #[cfg(any(test, feature = "test-keys"))]
    fn load_embedded() -> Result<Self, KeyError> {
        Self::from_files(TEST_CURRENT, TEST_NEXT)
    }

    #[cfg(not(any(test, feature = "test-keys")))]
    fn load_embedded() -> Result<Self, KeyError> {
        Self::release()
    }

    /// The release keys from `keys/`, whatever the build features.
    pub fn release() -> Result<Self, KeyError> {
        Self::from_files(RELEASE_CURRENT, RELEASE_NEXT)
    }

    fn from_files(current: &str, next: &str) -> Result<Self, KeyError> {
        let current = ReleaseKey::parse(KeySlot::Current, current)?;
        let next = ReleaseKey::parse(KeySlot::Next, next)?;
        if current.id == next.id {
            return Err(KeyError::DuplicateKeyId);
        }
        Ok(Self {
            keys: [current, next],
        })
    }

    /// Both keys, current first.
    pub fn keys(&self) -> &[ReleaseKey] {
        &self.keys
    }

    /// The key with `id`.
    pub fn get(&self, id: KeyId) -> Option<&ReleaseKey> {
        self.keys.iter().find(|k| k.id == id)
    }
}

/// The key ID in a minisign signature file (second line), without verifying anything.
pub(crate) fn signature_key_id(signature_file: &str) -> Option<KeyId> {
    key_id_of_base64(signature_file.lines().nth(1)?.trim())
}

/// Key IDs sit in bytes 2..10 of both the key and the signature encodings; decoding the
/// first 16 base64 characters (12 bytes) is enough to read them.
fn key_id_of_base64(line: &str) -> Option<KeyId> {
    let prefix = line.as_bytes().get(..16)?;
    let mut bytes = [0u8; 12];
    for (chunk, out) in prefix
        .as_chunks::<4>()
        .0
        .iter()
        .zip(bytes.as_chunks_mut::<3>().0)
    {
        let mut acc = 0u32;
        for &c in chunk {
            acc = (acc << 6) | u32::from(base64_value(c)?);
        }
        out.copy_from_slice(&acc.to_be_bytes()[1..]);
    }
    let mut id = [0u8; 8];
    id.copy_from_slice(&bytes[2..10]);
    Some(KeyId::from_le_bytes(id))
}

fn base64_value(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// A signed `keys.json` statement that retires or revokes an embedded key.
///
/// Statements never add trust: both keys they name must already be embedded, so a new key
/// reaches installs only by shipping in a release. The statement is honoured when the
/// successor outranks the revoked key and the signer is either the revoked key itself (a
/// planned retirement: the old key hands over to the new one) or the successor (recovery
/// after a compromise: the offline next key revokes the current one). A stolen current key
/// can therefore never revoke the next key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyStatement {
    /// Statement format, `1`.
    pub schema: u32,
    /// Always `gameweaver`.
    pub product: String,
    /// The key that stops being trusted.
    pub revoke_key_id: KeyId,
    /// The key that takes over; it must outrank the revoked key.
    pub successor_key_id: KeyId,
    /// When the statement was issued (informational).
    pub issued_at: Timestamp,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_keys_are_the_expected_pair() {
        let ring = KeyRing::release().unwrap();
        let [current, next] = &ring.keys;
        assert_eq!(current.id().to_string(), "072DE7A6B20128EC");
        assert_eq!(current.slot(), KeySlot::Current);
        assert_eq!(next.slot(), KeySlot::Next);
        assert_ne!(current.id(), next.id());
        assert_ne!(next.id().to_string(), "0000000000000000");
    }

    #[test]
    fn key_ids_match_the_minisign_comments() {
        for file in [RELEASE_CURRENT, RELEASE_NEXT, TEST_CURRENT, TEST_NEXT] {
            let key = ReleaseKey::parse(KeySlot::Current, file).unwrap();
            let comment = file.lines().next().unwrap();
            assert!(comment.ends_with(&key.id().to_string()), "{comment}");
        }
    }

    #[test]
    fn test_builds_embed_the_test_keys() {
        let ring = KeyRing::embedded().unwrap();
        let release = KeyRing::release().unwrap();
        for key in ring.keys() {
            assert!(release.get(key.id()).is_none());
        }
    }

    #[test]
    fn key_ids_parse_and_print() {
        let id: KeyId = "072de7a6b20128ec".parse().unwrap();
        assert_eq!(id.to_string(), "072DE7A6B20128EC");
        assert_eq!(serde_json::to_string(&id).unwrap(), "\"072DE7A6B20128EC\"");
        for bad in [
            "",
            "072DE7A6B20128E",
            "072DE7A6B20128ECA",
            "+72DE7A6B20128EC",
        ] {
            assert!(bad.parse::<KeyId>().is_err(), "{bad}");
        }
    }

    #[test]
    fn malformed_keys_and_duplicates_are_refused() {
        assert!(ReleaseKey::parse(KeySlot::Next, "untrusted comment: x\n").is_err());
        assert!(ReleaseKey::parse(KeySlot::Next, "not base64 at all").is_err());
        assert_eq!(
            KeyRing::from_files(RELEASE_CURRENT, RELEASE_CURRENT).unwrap_err(),
            KeyError::DuplicateKeyId
        );
    }
}
