//! Streaming SHA-256 and SHA-1 digests and verification.
//!
//! Verify a download before it is moved into place: either hash a staged file with
//! [`verify`], or write through [`crate::atomic::AtomicFile::create_verified`], which refuses to
//! commit content that does not match.

use std::fmt;
use std::io::{self, Read};

use sha1::Sha1;
use sha2::{Digest as _, Sha256};

/// Supported digest algorithms. SHA-1 is for vendor manifests that publish nothing stronger
/// (integrity only, not authenticity).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HashAlgorithm {
    /// SHA-256.
    Sha256,
    /// SHA-1.
    Sha1,
}

impl HashAlgorithm {
    /// Digest length in bytes.
    pub fn digest_len(self) -> usize {
        match self {
            Self::Sha256 => 32,
            Self::Sha1 => 20,
        }
    }
}

impl fmt::Display for HashAlgorithm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Sha256 => "sha256",
            Self::Sha1 => "sha1",
        })
    }
}

/// A digest value with its algorithm.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Digest {
    algorithm: HashAlgorithm,
    bytes: Vec<u8>,
}

/// A digest string or value that is malformed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DigestError {
    /// Wrong number of bytes or hex digits for the algorithm.
    #[error("a {0} digest has {1} hex digits")]
    Length(HashAlgorithm, usize),
    /// A character that is not a hex digit.
    #[error("digest contains a non-hex character")]
    NotHex,
}

impl Digest {
    /// A digest from raw bytes.
    pub fn from_bytes(algorithm: HashAlgorithm, bytes: &[u8]) -> Result<Self, DigestError> {
        if bytes.len() != algorithm.digest_len() {
            return Err(DigestError::Length(algorithm, algorithm.digest_len() * 2));
        }
        Ok(Self {
            algorithm,
            bytes: bytes.to_vec(),
        })
    }

    /// A digest from hex (either case).
    pub fn from_hex(algorithm: HashAlgorithm, hex: &str) -> Result<Self, DigestError> {
        if hex.len() != algorithm.digest_len() * 2 {
            return Err(DigestError::Length(algorithm, algorithm.digest_len() * 2));
        }
        let mut bytes = Vec::with_capacity(algorithm.digest_len());
        for [high, low] in hex.as_bytes().as_chunks::<2>().0 {
            let high = hex_value(*high).ok_or(DigestError::NotHex)?;
            let low = hex_value(*low).ok_or(DigestError::NotHex)?;
            bytes.push((high << 4) | low);
        }
        Ok(Self { algorithm, bytes })
    }

    /// The algorithm.
    pub fn algorithm(&self) -> HashAlgorithm {
        self.algorithm
    }

    /// The raw digest bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Lowercase hex.
    pub fn to_hex(&self) -> String {
        use fmt::Write as _;
        let mut out = String::with_capacity(self.bytes.len() * 2);
        for b in &self.bytes {
            let _ = write!(out, "{b:02x}");
        }
        out
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.algorithm, self.to_hex())
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.algorithm, self.to_hex())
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

/// Incremental hasher; also an [`io::Write`] sink.
#[derive(Clone)]
pub struct Hasher(HasherInner);

#[derive(Clone)]
enum HasherInner {
    Sha256(Sha256),
    Sha1(Sha1),
}

impl fmt::Debug for Hasher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Hasher({})", self.algorithm())
    }
}

impl Hasher {
    /// A new hasher for `algorithm`.
    pub fn new(algorithm: HashAlgorithm) -> Self {
        Self(match algorithm {
            HashAlgorithm::Sha256 => HasherInner::Sha256(Sha256::new()),
            HashAlgorithm::Sha1 => HasherInner::Sha1(Sha1::new()),
        })
    }

    /// The algorithm.
    pub fn algorithm(&self) -> HashAlgorithm {
        match self.0 {
            HasherInner::Sha256(_) => HashAlgorithm::Sha256,
            HasherInner::Sha1(_) => HashAlgorithm::Sha1,
        }
    }

    /// Feeds `data`.
    pub fn update(&mut self, data: &[u8]) {
        match &mut self.0 {
            HasherInner::Sha256(h) => h.update(data),
            HasherInner::Sha1(h) => h.update(data),
        }
    }

    /// The digest of everything fed so far.
    pub fn finalize(self) -> Digest {
        match self.0 {
            HasherInner::Sha256(h) => Digest {
                algorithm: HashAlgorithm::Sha256,
                bytes: h.finalize().to_vec(),
            },
            HasherInner::Sha1(h) => Digest {
                algorithm: HashAlgorithm::Sha1,
                bytes: h.finalize().to_vec(),
            },
        }
    }
}

impl io::Write for Hasher {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Content did not match the expected digest.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("hash mismatch: expected {expected}, got {actual}")]
pub struct HashMismatch {
    /// The digest that was required.
    pub expected: Digest,
    /// The digest of the content.
    pub actual: Digest,
}

impl HashMismatch {
    /// Stable error code.
    pub fn code(&self) -> &'static str {
        "hash_mismatch"
    }
}

/// [`verify`] failed.
#[derive(Debug, thiserror::Error)]
pub enum VerifyError {
    /// Reading failed.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// The content does not match.
    #[error(transparent)]
    Mismatch(#[from] HashMismatch),
}

/// Digest of everything `reader` yields, read in 64 KiB pieces.
pub fn digest_reader(mut reader: impl Read, algorithm: HashAlgorithm) -> io::Result<Digest> {
    let mut hasher = Hasher::new(algorithm);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize())
}

/// Reads `reader` to the end and checks its digest against `expected`. Run it on the staged
/// copy before the file is moved into place.
pub fn verify(reader: impl Read, expected: &Digest) -> Result<(), VerifyError> {
    let actual = digest_reader(reader, expected.algorithm())?;
    check(expected, actual)?;
    Ok(())
}

pub(crate) fn check(expected: &Digest, actual: Digest) -> Result<(), HashMismatch> {
    if actual == *expected {
        Ok(())
    } else {
        Err(HashMismatch {
            expected: expected.clone(),
            actual,
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const ABC_SHA1: &str = "a9993e364706816aba3e25717850c26c9cd0d89d";

    #[test]
    fn digests_match_known_vectors() {
        let sha256 = digest_reader(&b"abc"[..], HashAlgorithm::Sha256).unwrap();
        assert_eq!(sha256.to_hex(), ABC_SHA256);
        let sha1 = digest_reader(&b"abc"[..], HashAlgorithm::Sha1).unwrap();
        assert_eq!(sha1.to_hex(), ABC_SHA1);
    }

    #[test]
    fn streaming_equals_one_shot() {
        let data = vec![7u8; 200_000];
        let mut hasher = Hasher::new(HashAlgorithm::Sha256);
        for chunk in data.chunks(999) {
            hasher.update(chunk);
        }
        assert_eq!(
            hasher.finalize(),
            digest_reader(&data[..], HashAlgorithm::Sha256).unwrap()
        );
    }

    #[test]
    fn verify_accepts_match_and_rejects_mismatch() {
        let expected = Digest::from_hex(HashAlgorithm::Sha256, &ABC_SHA256.to_uppercase()).unwrap();
        verify(&b"abc"[..], &expected).unwrap();
        match verify(&b"abd"[..], &expected) {
            Err(VerifyError::Mismatch(m)) => {
                assert_eq!(m.expected, expected);
                assert_ne!(m.actual, expected);
                assert_eq!(m.code(), "hash_mismatch");
            }
            other => panic!("expected a mismatch, got {other:?}"),
        }
        // Same bytes under another algorithm never match.
        let sha1 = Digest::from_hex(HashAlgorithm::Sha1, ABC_SHA1).unwrap();
        assert!(verify(&b"abd"[..], &sha1).is_err());
    }

    #[test]
    fn rejects_malformed_hex() {
        assert!(matches!(
            Digest::from_hex(HashAlgorithm::Sha1, "abc"),
            Err(DigestError::Length(..))
        ));
        let bad = format!("{}zz", &ABC_SHA1[..38]);
        assert_eq!(
            Digest::from_hex(HashAlgorithm::Sha1, &bad),
            Err(DigestError::NotHex)
        );
    }
}
