//! `gw-woven enroll`: trade a one-time token for this host's client certificate.
//!
//! 1. The key is generated here and staged in the keystore before anything is sent, so a
//!    host that cannot store its identity never spends the token.
//! 2. The connection trusts the server only when its chain carries a CA whose key matches the
//!    `--ca-sha256` pin ([`tls::enrollment_config`]); a wrong pin fails the TLS handshake, so
//!    the token is never sent to a server that does not prove the pinned key.
//! 3. The answer is checked (the certificate fits the key and chains to the returned bundle,
//!    which must hold the pinned CA), then the certificate, bundle, `server.toml` and key are
//!    stored. From then on only that bundle is trusted.
//!
//! The token is read from an argument, a file or standard input (typed on a terminal it is not
//! shown), is wiped from memory after use, and is never logged or written anywhere.

use std::io::{IsTerminal, Read, Write};
#[cfg(unix)]
use std::os::fd::AsFd;
#[cfg(windows)]
use std::os::windows::io::AsHandle;
use std::path::PathBuf;

use gw_protocol::listener::{ENROLL_PATH, EnrollRequest, EnrollResponse};
#[cfg(unix)]
use rustix::termios::{LocalModes, OptionalActions, Termios, tcgetattr, tcsetattr};
use zeroize::Zeroizing;

#[cfg(windows)]
use super::console_windows_ffi::HiddenInput;
use super::tls::{self, KeyAndCsr};
use super::{ConnError, EnrolledServer, HostFacts, HttpError, ListenerHttp, ServerUrl};
use crate::config::normalize_fingerprint;
use crate::keystore::{IdentityFile, Keystore, KeystoreStatus};

/// Largest token file or standard input read, in bytes.
const MAX_TOKEN_INPUT: u64 = 4096;

/// A one-time enrollment token: 64 hex characters, wiped on drop and never shown.
#[derive(Clone)]
pub struct Token(Zeroizing<String>);

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token([redacted])")
    }
}

impl Token {
    /// Validate `text` (surrounding whitespace ignored). The error never echoes the input.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
            Ok(Self(Zeroizing::new(text.to_owned())))
        } else {
            Err("an enrollment token is 64 hex characters".to_owned())
        }
    }

    /// Wrap command-line text unchecked, so a mistyped token is never echoed in a clap
    /// error; [`TokenSource::read`] validates it.
    pub fn from_arg(text: &str) -> Result<Self, std::convert::Infallible> {
        Ok(Self(Zeroizing::new(text.to_owned())))
    }

    fn expose(&self) -> &str {
        &self.0
    }
}

/// Where the token comes from.
#[derive(Debug, Clone)]
pub enum TokenSource {
    /// Given on the command line.
    Arg(Token),
    /// Read from a file.
    File(PathBuf),
    /// Read from standard input; prompted for on a terminal.
    Stdin,
}

impl TokenSource {
    /// Read and validate the token.
    pub fn read(self) -> Result<Token, EnrollError> {
        match self {
            Self::Arg(token) => Token::parse(token.expose()).map_err(EnrollError::Token),
            Self::File(path) => {
                let file = std::fs::File::open(&path).map_err(|e| EnrollError::TokenInput {
                    from: path.display().to_string(),
                    reason: e.to_string(),
                })?;
                read_limited(file, &path.display().to_string())
            }
            Self::Stdin => {
                let stdin = std::io::stdin();
                if stdin.is_terminal() {
                    prompt_hidden(&stdin)
                } else {
                    read_limited(stdin.lock(), "standard input")
                }
            }
        }
    }
}

/// Ask for the token on the terminal without showing what is typed or pasted. When the echo
/// cannot be turned off, nothing is asked.
fn prompt_hidden(stdin: &std::io::Stdin) -> Result<Token, EnrollError> {
    let unreadable = |reason: String| EnrollError::TokenInput {
        from: "standard input".into(),
        reason,
    };
    #[cfg(unix)]
    let hidden = HiddenInput::new(stdin);
    #[cfg(windows)]
    let hidden = HiddenInput::new(stdin.as_handle());
    let hidden = hidden.map_err(|e| {
        unreadable(format!(
            "what is typed cannot be hidden here ({e}); use --token-file"
        ))
    })?;
    eprint!("Enrollment token (hidden): ");
    let _ = std::io::stderr().flush();
    let mut line = Zeroizing::new(String::new());
    let read = stdin.read_line(&mut line);
    drop(hidden);
    eprintln!();
    read.map_err(|e| unreadable(e.to_string()))?;
    Token::parse(&line).map_err(EnrollError::Token)
}

/// Terminal echo is off while this lives.
#[cfg(unix)]
struct HiddenInput<Fd: AsFd> {
    terminal: Fd,
    saved: Termios,
}

#[cfg(unix)]
impl<Fd: AsFd> HiddenInput<Fd> {
    fn new(terminal: Fd) -> std::io::Result<Self> {
        let saved = tcgetattr(&terminal)?;
        let mut silent = saved.clone();
        silent.local_modes.remove(LocalModes::ECHO);
        tcsetattr(&terminal, OptionalActions::Now, &silent)?;
        Ok(Self { terminal, saved })
    }
}

#[cfg(unix)]
impl<Fd: AsFd> Drop for HiddenInput<Fd> {
    fn drop(&mut self) {
        let _ = tcsetattr(&self.terminal, OptionalActions::Now, &self.saved);
    }
}

fn read_limited(reader: impl Read, from: &str) -> Result<Token, EnrollError> {
    let mut text = Zeroizing::new(String::new());
    reader
        .take(MAX_TOKEN_INPUT)
        .read_to_string(&mut text)
        .map_err(|e| EnrollError::TokenInput {
            from: from.to_owned(),
            reason: e.to_string(),
        })?;
    Token::parse(&text).map_err(EnrollError::Token)
}

/// Why enrollment failed.
#[derive(Debug, thiserror::Error)]
pub enum EnrollError {
    /// The token is malformed.
    #[error("{0}")]
    Token(String),
    /// The token could not be read.
    #[error("cannot read the token from {from}: {reason}")]
    TokenInput {
        /// Where it was read from.
        from: String,
        /// The underlying error.
        reason: String,
    },
    /// `--ca-sha256` is malformed.
    #[error("--ca-sha256: {0}")]
    Fingerprint(&'static str),
    /// The host already has an identity.
    #[error(
        "this host is already enrolled with {0}; pass --force to replace its identity (remove the old host on the server afterward)"
    )]
    AlreadyEnrolled(String),
    /// The identity could not be checked or stored.
    #[error(transparent)]
    Conn(#[from] ConnError),
    /// The server could not be reached, or its certificate was refused. The token was not
    /// sent when the TLS handshake failed.
    #[error("{0}")]
    Unreachable(String),
    /// The server refused the token.
    #[error(
        "enrollment refused: the token is wrong, used or expired, or its creator was disabled; create a new token"
    )]
    Refused,
    /// The server is throttling enrollment from this address.
    #[error("too many enrollment attempts from this address; try again in {0} s")]
    RateLimited(u64),
    /// The server answered with another error.
    #[error(transparent)]
    Server(HttpError),
    /// The server's answer does not hold together; nothing was stored.
    #[error("the server's answer is not usable: {0}; nothing was stored")]
    BadAnswer(String),
}

impl From<crate::keystore::KeystoreError> for EnrollError {
    fn from(error: crate::keystore::KeystoreError) -> Self {
        Self::Conn(error.into())
    }
}

impl From<tls::TlsError> for EnrollError {
    fn from(error: tls::TlsError) -> Self {
        Self::Conn(error.into())
    }
}

/// What to enroll with.
#[derive(Debug, Clone)]
pub struct Enrollment {
    /// The server from the enrollment command.
    pub server: ServerUrl,
    /// The CA fingerprint from the enrollment command, normalized.
    pub ca_sha256: String,
    /// What the host reports about itself.
    pub facts: HostFacts,
    /// Woven release reported to the server.
    pub woven_version: String,
    /// Replace an existing identity.
    pub force: bool,
}

impl Enrollment {
    /// Enrollment for `server` pinned to `ca_sha256`, with this machine's facts.
    pub fn new(server: &str, ca_sha256: &str, force: bool) -> Result<Self, EnrollError> {
        Ok(Self {
            server: ServerUrl::parse(server)?,
            ca_sha256: normalize_fingerprint(ca_sha256).map_err(EnrollError::Fingerprint)?,
            facts: HostFacts::current(),
            woven_version: super::woven_version(),
            force,
        })
    }

    /// Enroll, storing the identity in `keystore`. Returns what was written to `server.toml`.
    pub async fn run(
        &self,
        keystore: &Keystore,
        token: Token,
    ) -> Result<EnrolledServer, EnrollError> {
        if !self.force && keystore.status()? == KeystoreStatus::Enrolled {
            let server = EnrolledServer::read(keystore)
                .ok()
                .flatten()
                .map_or_else(|| "a server".to_owned(), |s| s.server_url);
            return Err(EnrollError::AlreadyEnrolled(server));
        }
        keystore.require_service_owner()?;
        keystore.ensure_parent()?;
        let fresh = KeyAndCsr::generate()?;
        keystore.write_staged(IdentityFile::ClientKey, fresh.key_pem().as_bytes())?;
        let result = self.exchange(keystore, &fresh, token).await;
        if result.is_err() {
            let _ = keystore.discard_staged(IdentityFile::ClientKey);
        }
        result
    }

    async fn exchange(
        &self,
        keystore: &Keystore,
        fresh: &KeyAndCsr,
        token: Token,
    ) -> Result<EnrolledServer, EnrollError> {
        let http = ListenerHttp::new(&self.server, tls::enrollment_config(&self.ca_sha256)?)
            .map_err(|e| EnrollError::Unreachable(e.to_string()))?;
        let request = EnrollRequest {
            token: token.expose().to_owned(),
            csr_pem: fresh.csr_pem().to_owned(),
            hostname: self.facts.hostname.clone(),
            os: self.facts.os.clone(),
            arch: self.facts.arch.clone(),
            woven_version: self.woven_version.clone(),
        };
        drop(token);
        let answer = http.post::<_, EnrollResponse>(ENROLL_PATH, &request).await;
        let mut request = request;
        zeroize::Zeroize::zeroize(&mut request.token);
        let response = match answer {
            Ok(response) => response,
            Err(HttpError::Transport { detail, .. }) => {
                return Err(EnrollError::Unreachable(format!(
                    "cannot reach {}: {detail}",
                    self.server.origin()
                )));
            }
            Err(HttpError::Refused { status: 401, .. }) => return Err(EnrollError::Refused),
            Err(HttpError::Refused {
                status: 429,
                retry_after_secs,
                ..
            }) => return Err(EnrollError::RateLimited(retry_after_secs.unwrap_or(60))),
            Err(other) => return Err(EnrollError::Server(other)),
        };
        self.store(keystore, fresh, &response)
    }

    fn store(
        &self,
        keystore: &Keystore,
        fresh: &KeyAndCsr,
        response: &EnrollResponse,
    ) -> Result<EnrolledServer, EnrollError> {
        let bad = |why: String| EnrollError::BadAnswer(why);
        let key = tls::key_from_pem(fresh.key_pem().as_bytes())?;
        let cert = tls::certs_from_pem(response.cert_pem.as_bytes())
            .map_err(|e| bad(e.to_string()))?
            .into_iter()
            .next()
            .ok_or_else(|| bad("no certificate".into()))?;
        let roots = tls::certs_from_pem(response.ca_bundle_pem.as_bytes())
            .map_err(|e| bad(format!("CA bundle: {e}")))?;
        if !roots
            .iter()
            .any(|root| tls::spki_sha256(root).is_ok_and(|fp| fp == self.ca_sha256))
        {
            return Err(bad("the CA bundle does not hold the pinned CA".into()));
        }
        tls::check_client_cert(&cert, &key, &roots).map_err(|e| bad(e.to_string()))?;
        let host_id =
            tls::common_name(&cert).ok_or_else(|| bad("the certificate names no host".into()))?;
        if host_id != response.host_id {
            return Err(bad("the certificate names another host".into()));
        }
        let server = EnrolledServer {
            server_url: self.server.origin(),
            ca_sha256: self.ca_sha256.clone(),
            host_id,
        };
        keystore.write(IdentityFile::CaBundle, response.ca_bundle_pem.as_bytes())?;
        keystore.write(IdentityFile::ClientCert, response.cert_pem.as_bytes())?;
        server.write(keystore)?;
        keystore.commit_staged(IdentityFile::ClientKey)?;
        Ok(server)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn hex64() -> String {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).unwrap();
        bytes.iter().fold(String::new(), |mut hex, b| {
            use std::fmt::Write as _;
            let _ = write!(hex, "{b:02x}");
            hex
        })
    }

    #[test]
    fn tokens_are_validated_without_echo() {
        let token = hex64();
        let parsed = Token::parse(&format!("  {token}\n")).unwrap();
        assert_eq!(parsed.expose(), token);
        assert_eq!(format!("{parsed:?}"), "Token([redacted])");
        let err = Token::parse("zz-not-a-token").unwrap_err();
        assert!(!err.contains("zz-not"), "{err}");
        assert!(Token::parse(&token[..63]).is_err());
    }

    #[test]
    fn token_files_are_read_and_capped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token");
        let token = hex64();
        std::fs::write(&path, format!("{token}\n")).unwrap();
        let read = TokenSource::File(path.clone()).read().unwrap();
        assert_eq!(read.expose(), token);
        std::fs::write(&path, "x".repeat(10_000)).unwrap();
        assert!(matches!(
            TokenSource::File(path).read(),
            Err(EnrollError::Token(_))
        ));
        assert!(matches!(
            TokenSource::File(dir.path().join("absent")).read(),
            Err(EnrollError::TokenInput { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn hidden_input_turns_echo_off_and_back_on() {
        use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};

        let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&controller).unwrap();
        unlockpt(&controller).unwrap();
        let name = ptsname(&controller, Vec::new()).unwrap();
        let terminal = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(name.to_str().unwrap())
            .unwrap();
        let echoes = || {
            tcgetattr(&terminal)
                .unwrap()
                .local_modes
                .contains(LocalModes::ECHO)
        };
        assert!(echoes());
        let hidden = HiddenInput::new(&terminal).unwrap();
        assert!(!echoes());
        drop(hidden);
        assert!(echoes());
    }

    #[cfg(unix)]
    #[test]
    fn hidden_input_needs_a_terminal() {
        let file = tempfile::tempfile().unwrap();
        assert!(HiddenInput::new(&file).is_err());
    }

    #[test]
    fn enrollment_arguments_are_validated() {
        let fp = "AB:".repeat(31) + "AB";
        let enrollment = Enrollment::new("https://gw.example.test:7443", &fp, false).unwrap();
        assert_eq!(enrollment.ca_sha256, "ab".repeat(32));
        assert!(Enrollment::new("http://gw.example.test", &fp, false).is_err());
        assert!(matches!(
            Enrollment::new("https://gw.example.test", "abc", false),
            Err(EnrollError::Fingerprint(_))
        ));
    }

    #[tokio::test]
    async fn an_enrolled_host_is_not_replaced_without_force() {
        let dir = tempfile::tempdir().unwrap();
        let keystore = Keystore::new(
            dir.path().join("identity"),
            crate::keystore::Principal::CurrentUser,
        )
        .unwrap();
        keystore
            .write(IdentityFile::ClientKey, b"existing")
            .unwrap();
        let fp = "ab".repeat(32);
        let enrollment = Enrollment::new("https://127.0.0.1:9", &fp, false).unwrap();
        let token = Token::parse(&hex64()).unwrap();
        let err = enrollment.run(&keystore, token).await.unwrap_err();
        assert!(matches!(err, EnrollError::AlreadyEnrolled(_)), "{err}");
        let key = keystore.read(IdentityFile::ClientKey).unwrap().unwrap();
        assert_eq!(key.expose().as_slice(), b"existing");
    }

    #[tokio::test]
    async fn an_unreachable_server_leaves_no_staged_key() {
        let dir = tempfile::tempdir().unwrap();
        let keystore = Keystore::new(
            dir.path().join("identity"),
            crate::keystore::Principal::CurrentUser,
        )
        .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let fp = "ab".repeat(32);
        let enrollment = Enrollment::new(&format!("https://127.0.0.1:{port}"), &fp, false).unwrap();
        let err = enrollment
            .run(&keystore, Token::parse(&hex64()).unwrap())
            .await
            .unwrap_err();
        assert!(matches!(err, EnrollError::Unreachable(_)), "{err}");
        assert!(
            keystore
                .read_staged(IdentityFile::ClientKey)
                .unwrap()
                .is_none()
        );
        assert_eq!(keystore.status().unwrap(), KeystoreStatus::NotEnrolled);
    }
}
