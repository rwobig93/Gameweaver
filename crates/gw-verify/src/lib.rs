//! `gw-verify`: the standalone signature checker the install scripts run on hosts without
//! minisign 2.0+.
//!
//! It checks small signed files (manifests and `SHA256SUMS`, never artifacts) against the
//! release keys embedded at build time: the current key, then the next key. There is no
//! option to pass a key, a key file or a trusted comment, so a caller can never point it at
//! another key. It cannot see key revocations, which live in the update helper's trust
//! state.
//!
//! Exit codes: 0 valid signature (the signer key ID is printed), 1 invalid signature or a key
//! that is not embedded, 2 usage, I/O or size errors. Output never includes file contents.

#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

use minisign_verify::{PublicKey, Signature};

/// Largest file checked.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Largest signature read.
pub const MAX_SIGNATURE_BYTES: u64 = 16 * 1024;
/// The release version this checker was built for.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Exit code for a valid signature.
pub const EXIT_VALID: u8 = 0;
/// Exit code for an invalid signature or one by a key that is not embedded.
pub const EXIT_INVALID: u8 = 1;
/// Exit code for usage, I/O and size errors.
pub const EXIT_ERROR: u8 = 2;

const RELEASE_KEY_FILES: [&str; 2] = [
    include_str!("../../../keys/release-signing.pub"),
    include_str!("../../../keys/release-signing-next.pub"),
];
#[cfg(any(test, feature = "test-keys"))]
const TEST_KEY_FILES: [&str; 2] = [
    include_str!("../../gw-update/tests/fixtures/keys/test-current.pub"),
    include_str!("../../gw-update/tests/fixtures/keys/test-next.pub"),
];

const USAGE: &str = "usage: gw-verify verify <file> <signature>\n       gw-verify keys\n";

/// One embedded public key and its minisign key ID.
#[derive(Debug, Clone)]
pub struct EmbeddedKey {
    id: String,
    key: PublicKey,
}

impl EmbeddedKey {
    /// Reads a minisign `.pub` file.
    pub fn parse(file: &str) -> Option<Self> {
        let line = file
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("untrusted comment:"))?;
        let key = PublicKey::from_base64(line).ok()?;
        Some(Self {
            id: key_id_of_base64(line)?,
            key,
        })
    }

    /// The key ID as minisign prints it.
    pub fn id(&self) -> &str {
        &self.id
    }
}

/// The release keys, current then next, whatever the build features.
pub fn release_keys() -> Option<[EmbeddedKey; 2]> {
    parse_pair(RELEASE_KEY_FILES)
}

/// The keys this build trusts: the release keys, or the test keys with `test-keys`.
pub fn embedded_keys() -> Option<[EmbeddedKey; 2]> {
    #[cfg(any(test, feature = "test-keys"))]
    let files = TEST_KEY_FILES;
    #[cfg(not(any(test, feature = "test-keys")))]
    let files = RELEASE_KEY_FILES;
    parse_pair(files)
}

fn parse_pair(files: [&str; 2]) -> Option<[EmbeddedKey; 2]> {
    let [current, next] = files;
    Some([EmbeddedKey::parse(current)?, EmbeddedKey::parse(next)?])
}

/// The embedded key ID that signed `content`, or `None` when the signature is malformed,
/// invalid or by a key that is not embedded.
pub fn signer(keys: &[EmbeddedKey], content: &[u8], signature: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(signature).ok()?.trim_start();
    let parsed = Signature::decode(text).ok()?;
    keys.iter()
        .find(|k| k.key.verify(content, &parsed, false).is_ok())
        .map(|k| k.id.clone())
}

/// Runs the CLI with `args` (without the program name) and returns the exit code.
pub fn run(args: &[OsString], out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let Some(keys) = embedded_keys() else {
        let _ = err.write_all(b"gw-verify: the embedded keys are malformed\n");
        return EXIT_ERROR;
    };
    match args {
        [command] if command == "keys" => {
            let [current, next] = &keys;
            let text = format!(
                "gw-verify {VERSION}\ncurrent {}\nnext {}\n",
                current.id(),
                next.id()
            );
            if out.write_all(text.as_bytes()).is_err() {
                return EXIT_ERROR;
            }
            EXIT_VALID
        }
        [command, file, signature] if command == "verify" => {
            verify_files(&keys, Path::new(file), Path::new(signature), out, err)
        }
        _ => {
            let _ = err.write_all(USAGE.as_bytes());
            EXIT_ERROR
        }
    }
}

fn verify_files(
    keys: &[EmbeddedKey],
    file: &Path,
    signature: &Path,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    let content = match read_capped(file, MAX_FILE_BYTES) {
        Ok(bytes) => bytes,
        Err(problem) => {
            let _ = report(err, "file", problem);
            return EXIT_ERROR;
        }
    };
    let sig = match read_capped(signature, MAX_SIGNATURE_BYTES) {
        Ok(bytes) => bytes,
        Err(problem) => {
            let _ = report(err, "signature", problem);
            return EXIT_ERROR;
        }
    };
    let Some(id) = signer(keys, &content, &sig) else {
        let _ = writeln!(
            err,
            "gw-verify: the signature is invalid or not by an embedded release key"
        );
        return EXIT_INVALID;
    };
    if writeln!(out, "valid signature by key {id}").is_err() {
        return EXIT_ERROR;
    }
    EXIT_VALID
}

/// Reads at most `cap` bytes of `path`, refusing anything larger.
fn read_capped(path: &Path, cap: u64) -> Result<Vec<u8>, &'static str> {
    let file = File::open(path).map_err(|_| "cannot be read")?;
    let mut bytes = Vec::new();
    file.take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "cannot be read")?;
    if bytes.len() as u64 > cap {
        return Err("is larger than allowed");
    }
    Ok(bytes)
}

fn report(err: &mut dyn Write, what: &str, problem: &str) -> io::Result<()> {
    writeln!(err, "gw-verify: the {what} {problem}")
}

/// Key IDs sit in bytes 2..10 of the key encoding; the first 16 base64 characters decode to
/// the first 12 bytes.
fn key_id_of_base64(line: &str) -> Option<String> {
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
            let value = match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return None,
            };
            acc = (acc << 6) | u32::from(value);
        }
        out.copy_from_slice(&acc.to_be_bytes()[1..]);
    }
    let mut id = [0u8; 8];
    id.copy_from_slice(&bytes[2..10]);
    Some(format!("{:016X}", u64::from_le_bytes(id)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_build_keys_are_the_release_pair() {
        let [current, next] = release_keys().unwrap();
        assert_eq!(current.id(), "072DE7A6B20128EC");
        assert_eq!(next.id().len(), 16);
        assert_ne!(current.id(), next.id());
        let comment = RELEASE_KEY_FILES[1].lines().next().unwrap();
        assert!(comment.ends_with(next.id()), "{comment}");
    }

    #[test]
    fn test_builds_embed_the_test_keys() {
        let [current, next] = embedded_keys().unwrap();
        assert_eq!(current.id(), "B5F2663E7EDC6CE1");
        assert_eq!(next.id(), "CD9AA4B0280336EE");
    }

    #[test]
    fn usage_errors_exit_2() {
        let cases: [&[&str]; 5] = [
            &[],
            &["keys", "extra"],
            &["verify", "a"],
            &["verify", "a", "b", "c"],
            &["verify-with-key", "a", "b"],
        ];
        for args in cases {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            assert_eq!(run(&args, &mut out, &mut err), EXIT_ERROR, "{args:?}");
            assert_eq!(out, b"");
            assert!(String::from_utf8(err).unwrap().starts_with("usage:"));
        }
    }
}
