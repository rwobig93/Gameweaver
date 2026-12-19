//! Runtime IPC between a shim and Woven: framing, messages and the mutual HMAC handshake.
//!
//! Every frame is a 4-byte big-endian length followed by that many bytes of JSON, at most
//! [`MAX_FRAME`]. A frame over the cap ends the connection before its body is read.
//!
//! The shim dials and sends [`Message::Hello`] with a fresh nonce. Woven checks the peer's
//! OS identity against the server's runtime record, then answers [`Message::Challenge`] with
//! its own nonce and proof. The shim checks Woven's proof before it proves anything itself,
//! so a process squatting on the endpoint learns nothing, then sends [`Message::Proof`].
//! Woven answers [`Message::Welcome`] or [`Message::Rejected`]. Only after `Welcome` do the
//! other messages flow. Proofs are HMAC-SHA256 under the per-launch secret over
//! `woven|<server>|<shim nonce>|<woven nonce>` and `shim|<server>|<woven nonce>|<shim nonce>`.
//!
//! Versions: each side speaks its [`ProtocolPolicy::current`] version and accepts down to
//! [`ProtocolPolicy::oldest`]. Woven picks the lower of the two current versions, so a
//! running shim keeps working across a Woven update or rollback by one version.

use std::fmt;

use aws_lc_rs::hmac;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use uuid::Uuid;
use zeroize::Zeroizing;

/// Protocol version this build speaks.
pub const SHIM_PROTOCOL: u16 = 1;
/// Oldest protocol version this build accepts: always the current or the previous one.
pub const OLDEST_SHIM_PROTOCOL: u16 = 1;
/// Largest frame body in bytes.
pub const MAX_FRAME: usize = 64 * 1024;
/// Largest console line in bytes; longer output is split into several lines.
pub const MAX_LINE_BYTES: usize = 4096;
/// Largest stdin line Woven may send, without the line ending.
pub const MAX_STDIN_BYTES: usize = 4096;
/// Length of the per-launch secret in bytes.
pub const SECRET_LEN: usize = 32;
/// Shortest per-launch secret either side accepts.
pub const MIN_SECRET_LEN: usize = 32;
/// Longest per-launch secret either side accepts.
pub const MAX_SECRET_LEN: usize = 256;
/// Length of a handshake nonce in bytes.
pub const NONCE_LEN: usize = 32;

/// Protocol versions one side speaks and accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtocolPolicy {
    /// The version this side prefers.
    pub current: u16,
    /// The oldest version this side still accepts.
    pub oldest: u16,
}

impl Default for ProtocolPolicy {
    fn default() -> Self {
        Self {
            current: SHIM_PROTOCOL,
            oldest: OLDEST_SHIM_PROTOCOL,
        }
    }
}

impl ProtocolPolicy {
    /// The version to speak with a peer whose current version is `peer`, or `None` when the
    /// two cannot talk.
    pub fn negotiate(self, peer: u16) -> Option<u16> {
        let chosen = self.current.min(peer);
        self.accepts(chosen).then_some(chosen)
    }

    /// Whether this side can speak `version`.
    pub fn accepts(self, version: u16) -> bool {
        version >= self.oldest && version <= self.current && version > 0
    }
}

/// Which stream a console line came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stream {
    /// Standard output.
    Out,
    /// Standard error.
    Err,
}

/// One line of game output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsoleLine {
    /// Sequence number, starting at 1 for each launch and increasing by one per line.
    pub seq: u64,
    /// Source stream.
    pub stream: Stream,
    /// Unix milliseconds when the shim read the line.
    pub at_ms: i64,
    /// The line without its ending, lossily decoded as UTF-8, at most [`MAX_LINE_BYTES`].
    pub text: String,
}

/// How Woven asks the shim to stop the game.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopMode {
    /// Run the stop spec, then kill the game when the graceful timeout passes.
    Graceful,
    /// Kill the game tree at once.
    Kill,
}

/// Why the game's launch ended, as recorded in `last-exit.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitReason {
    /// The game exited on its own, without a stop request.
    Exited,
    /// Woven asked for a graceful stop.
    Stop,
    /// Woven asked for a kill.
    Killed,
    /// The service manager or the host shut the shim down (SIGTERM on Linux, a service or
    /// console shutdown event on Windows); the stop spec ran.
    Shutdown,
    /// The game could not be started.
    SpawnFailed,
}

impl ExitReason {
    /// Whether the exit followed a stop request, so it is not a crash.
    pub const fn requested(self) -> bool {
        matches!(self, Self::Stop | Self::Killed | Self::Shutdown)
    }

    /// The wire and file name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exited => "exited",
            Self::Stop => "stop",
            Self::Killed => "killed",
            Self::Shutdown => "shutdown",
            Self::SpawnFailed => "spawn_failed",
        }
    }
}

/// How the game's launch ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitReport {
    /// Exit code, when the game exited with one.
    pub code: Option<i32>,
    /// Terminating signal (Linux), when the game was killed by one.
    pub signal: Option<i32>,
    /// Unix seconds of the exit.
    pub at: i64,
    /// Why it ended.
    pub reason: ExitReason,
    /// Last console sequence number of the launch.
    pub last_seq: u64,
}

/// Generic reason Woven gives a rejected peer; the detail stays in Woven's log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectReason {
    /// No runtime record for the server, or it belongs to another launch.
    UnknownServer,
    /// The peer is not the recorded shim, or its proof is wrong.
    NotAuthorized,
    /// No common protocol version.
    UnsupportedProtocol,
    /// The peer broke the protocol.
    ProtocolError,
}

/// Every IPC message. `type` names the variant on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    /// Shim to Woven, first frame.
    Hello {
        /// The shim's current protocol version.
        protocol: u16,
        /// The server the shim runs.
        server_id: Uuid,
        /// The launch the shim belongs to.
        launch_id: Uuid,
        /// The shim build.
        shim_version: String,
        /// The shim's process id as it sees it; Woven checks the OS peer id instead.
        pid: u32,
        /// The shim's handshake nonce.
        nonce: Hex,
    },
    /// Woven to shim: the chosen version, Woven's nonce and its proof.
    Challenge {
        /// The version both sides speak from now on.
        protocol: u16,
        /// Woven's handshake nonce.
        nonce: Hex,
        /// HMAC over `woven|<server>|<shim nonce>|<woven nonce>`.
        proof: Hex,
    },
    /// Shim to Woven: the shim's proof.
    Proof {
        /// HMAC over `shim|<server>|<woven nonce>|<shim nonce>`.
        proof: Hex,
    },
    /// Woven to shim: the handshake succeeded.
    Welcome,
    /// Woven to shim: the handshake failed; the connection closes.
    Rejected {
        /// Why, without detail.
        reason: RejectReason,
    },
    /// Shim to Woven: console lines `from_seq` onwards, in order and contiguous.
    ConsoleLines {
        /// Sequence number of the first line.
        from_seq: u64,
        /// The lines.
        lines: Vec<ConsoleLine>,
    },
    /// Woven to shim: send every line after `since_seq`, then keep streaming.
    Replay {
        /// Last sequence number Woven already has.
        since_seq: u64,
    },
    /// Woven to shim: write `line` and a newline to the game's stdin.
    Stdin {
        /// The line, without a line ending.
        line: String,
    },
    /// Woven to shim: stop the game.
    Stop {
        /// Graceful or kill.
        mode: StopMode,
    },
    /// Shim to Woven: the game exited. Written to `last-exit.json` before it is sent.
    Exited(ExitReport),
    /// Woven to shim: the exit report is stored; the shim may exit.
    ExitedAck,
    /// Liveness probe; answered with `Pong`.
    Ping {
        /// Echoed back.
        id: u64,
    },
    /// Answer to `Ping`.
    Pong {
        /// The probe's id.
        id: u64,
    },
    /// A message type from a newer protocol; ignored after the handshake.
    #[serde(other)]
    Unknown,
}

impl Message {
    /// The wire name of the message type, for logs.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Hello { .. } => "hello",
            Self::Challenge { .. } => "challenge",
            Self::Proof { .. } => "proof",
            Self::Welcome => "welcome",
            Self::Rejected { .. } => "rejected",
            Self::ConsoleLines { .. } => "console_lines",
            Self::Replay { .. } => "replay",
            Self::Stdin { .. } => "stdin",
            Self::Stop { .. } => "stop",
            Self::Exited(_) => "exited",
            Self::ExitedAck => "exited_ack",
            Self::Ping { .. } => "ping",
            Self::Pong { .. } => "pong",
            Self::Unknown => "unknown",
        }
    }
}

/// Bytes carried as lowercase hex (nonces and proofs).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Hex(Vec<u8>);

impl Hex {
    /// Wraps raw bytes.
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// The raw bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Lowercase hex text.
    pub fn to_hex(&self) -> String {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(self.0.len() * 2);
        for byte in &self.0 {
            out.push(char::from(DIGITS[usize::from(byte >> 4)]));
            out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
        }
        out
    }
}

impl fmt::Debug for Hex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Hex({} bytes)", self.0.len())
    }
}

impl TryFrom<String> for Hex {
    type Error = String;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        // Nonces and proofs are 32 bytes; anything much longer is not ours.
        if !text.len().is_multiple_of(2) || text.len() > 256 {
            return Err("hex field has a bad length".to_owned());
        }
        let digit = |c: u8| match c {
            b'0'..=b'9' => Ok(c - b'0'),
            b'a'..=b'f' => Ok(c - b'a' + 10),
            _ => Err("hex field has a bad digit".to_owned()),
        };
        text.as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| Ok((digit(pair[0])? << 4) | digit(pair[1])?))
            .collect::<Result<Vec<u8>, String>>()
            .map(Self)
    }
}

impl From<Hex> for String {
    fn from(hex: Hex) -> Self {
        hex.to_hex()
    }
}

/// A framing, encoding or transport failure.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// The peer announced a frame over [`MAX_FRAME`] or an empty one.
    #[error("frame of {0} bytes is outside the allowed size")]
    BadSize(usize),
    /// The frame is not a valid message.
    #[error("frame is not a valid message: {0}")]
    Decode(String),
    /// The message could not be encoded within [`MAX_FRAME`].
    #[error("message does not fit in one frame")]
    TooLarge,
    /// The connection closed cleanly between frames.
    #[error("connection closed")]
    Closed,
    /// Reading or writing failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Encodes `message` as one frame: length prefix and JSON body.
pub fn encode(message: &Message) -> Result<Vec<u8>, FrameError> {
    let body = serde_json::to_vec(message).map_err(|e| FrameError::Decode(e.to_string()))?;
    if body.len() > MAX_FRAME {
        return Err(FrameError::TooLarge);
    }
    let len = u32::try_from(body.len()).map_err(|_| FrameError::TooLarge)?;
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&len.to_be_bytes());
    frame.extend_from_slice(&body);
    Ok(frame)
}

/// Writes one frame and flushes.
pub async fn write_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &Message,
) -> Result<(), FrameError> {
    let frame = encode(message)?;
    writer.write_all(&frame).await?;
    writer.flush().await?;
    Ok(())
}

/// Reads one frame. A length over [`MAX_FRAME`] fails before any body byte is read.
pub async fn read_message<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Message, FrameError> {
    let mut len = [0_u8; 4];
    match reader.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(FrameError::Closed),
        Err(e) => return Err(FrameError::Io(e)),
    }
    let len = usize::try_from(u32::from_be_bytes(len)).unwrap_or(usize::MAX);
    if len == 0 || len > MAX_FRAME {
        return Err(FrameError::BadSize(len));
    }
    let mut body = vec![0_u8; len];
    reader.read_exact(&mut body).await?;
    serde_json::from_slice(&body).map_err(|e| FrameError::Decode(e.to_string()))
}

/// Exact size of `text` once JSON-escaped, without the quotes. Used to fill frames up to the
/// cap without encoding twice.
pub fn json_text_len(text: &str) -> usize {
    text.bytes()
        .map(|b| match b {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 0x08 | 0x0c => 2,
            0..=0x1f => 6,
            _ => 1,
        })
        .sum()
}

/// Upper bound of one encoded [`ConsoleLine`] in a `console_lines` frame.
pub fn console_line_frame_len(line: &ConsoleLine) -> usize {
    // {"seq":u64,"stream":"err","at_ms":i64,"text":""} is at most 82 bytes, plus a comma.
    json_text_len(&line.text) + 100
}

/// A fresh random nonce.
pub fn nonce() -> Result<Hex, CryptoError> {
    let mut bytes = vec![0_u8; NONCE_LEN];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| CryptoError)?;
    Ok(Hex(bytes))
}

/// A fresh per-launch secret.
pub fn generate_secret() -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    let mut bytes = Zeroizing::new(vec![0_u8; SECRET_LEN]);
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| CryptoError)?;
    Ok(bytes)
}

/// The random generator failed.
#[derive(Debug, thiserror::Error)]
#[error("random generator failed")]
pub struct CryptoError;

/// Which side a proof belongs to; part of the signed text, so one side's proof never
/// verifies as the other's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofRole {
    /// Woven's proof, checked by the shim.
    Woven,
    /// The shim's proof, checked by Woven.
    Shim,
}

fn proof_input(role: ProofRole, server_id: Uuid, shim_nonce: &Hex, woven_nonce: &Hex) -> String {
    let server = server_id.hyphenated();
    match role {
        ProofRole::Woven => format!(
            "woven|{server}|{}|{}",
            shim_nonce.to_hex(),
            woven_nonce.to_hex()
        ),
        ProofRole::Shim => format!(
            "shim|{server}|{}|{}",
            woven_nonce.to_hex(),
            shim_nonce.to_hex()
        ),
    }
}

/// The proof `role` sends for this handshake.
pub fn proof(
    secret: &[u8],
    role: ProofRole,
    server_id: Uuid,
    shim_nonce: &Hex,
    woven_nonce: &Hex,
) -> Hex {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret);
    let input = proof_input(role, server_id, shim_nonce, woven_nonce);
    Hex(hmac::sign(&key, input.as_bytes()).as_ref().to_vec())
}

/// Checks a proof in constant time.
pub fn verify_proof(
    secret: &[u8],
    role: ProofRole,
    server_id: Uuid,
    shim_nonce: &Hex,
    woven_nonce: &Hex,
    proof: &Hex,
) -> bool {
    if shim_nonce.as_bytes().len() != NONCE_LEN || woven_nonce.as_bytes().len() != NONCE_LEN {
        return false;
    }
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret);
    let input = proof_input(role, server_id, shim_nonce, woven_nonce);
    hmac::verify(&key, input.as_bytes(), proof.as_bytes()).is_ok()
}

/// Whether `line` may be written to a game's stdin: at most [`MAX_STDIN_BYTES`], without
/// line breaks or NUL.
pub fn valid_stdin_line(line: &str) -> bool {
    line.len() <= MAX_STDIN_BYTES && !line.bytes().any(|b| matches!(b, b'\n' | b'\r' | 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> Uuid {
        Uuid::parse_str("4ab0c92f-e353-4d23-9a97-0f2881ff3097").unwrap()
    }

    #[test]
    fn the_oldest_accepted_version_is_the_current_or_the_previous_one() {
        assert_eq!(OLDEST_SHIM_PROTOCOL, SHIM_PROTOCOL.saturating_sub(1).max(1));
    }

    #[test]
    fn negotiation_picks_the_lower_current_version_within_range() {
        let woven = ProtocolPolicy {
            current: 2,
            oldest: 1,
        };
        assert_eq!(woven.negotiate(1), Some(1));
        assert_eq!(woven.negotiate(2), Some(2));
        assert_eq!(woven.negotiate(3), Some(2));
        assert_eq!(woven.negotiate(0), None);
        let strict = ProtocolPolicy {
            current: 3,
            oldest: 2,
        };
        assert_eq!(strict.negotiate(1), None);
        assert!(!strict.accepts(4));
    }

    #[tokio::test]
    async fn frames_round_trip_and_oversized_lengths_fail_before_the_body() {
        let message = Message::Stdin {
            line: "say hi".to_owned(),
        };
        let frame = encode(&message).unwrap();
        let mut reader = frame.as_slice();
        assert_eq!(read_message(&mut reader).await.unwrap(), message);

        let mut big = u32::try_from(MAX_FRAME + 1).unwrap().to_be_bytes().to_vec();
        big.extend_from_slice(b"{}");
        let mut reader = big.as_slice();
        assert!(matches!(
            read_message(&mut reader).await,
            Err(FrameError::BadSize(n)) if n == MAX_FRAME + 1
        ));
        let empty = 0_u32.to_be_bytes();
        let mut reader = empty.as_slice();
        assert!(matches!(
            read_message(&mut reader).await,
            Err(FrameError::BadSize(0))
        ));
        let mut reader: &[u8] = &[];
        assert!(matches!(
            read_message(&mut reader).await,
            Err(FrameError::Closed)
        ));
    }

    #[test]
    fn unknown_message_types_decode_as_unknown() {
        let parsed: Message = serde_json::from_str(r#"{"type":"future_thing","x":1}"#).unwrap();
        assert_eq!(parsed, Message::Unknown);
        let wire = serde_json::to_string(&Message::Welcome).unwrap();
        assert_eq!(wire, r#"{"type":"welcome"}"#);
    }

    #[test]
    fn proofs_are_bound_to_role_server_nonces_and_secret() {
        let secret = [7_u8; SECRET_LEN];
        let other_secret = [8_u8; SECRET_LEN];
        let shim_nonce = Hex(vec![1; NONCE_LEN]);
        let woven_nonce = Hex(vec![2; NONCE_LEN]);
        let woven = proof(
            &secret,
            ProofRole::Woven,
            server(),
            &shim_nonce,
            &woven_nonce,
        );
        assert!(verify_proof(
            &secret,
            ProofRole::Woven,
            server(),
            &shim_nonce,
            &woven_nonce,
            &woven
        ));
        // The same proof is not valid for the other role (reflection).
        assert!(!verify_proof(
            &secret,
            ProofRole::Shim,
            server(),
            &shim_nonce,
            &woven_nonce,
            &woven
        ));
        assert!(!verify_proof(
            &other_secret,
            ProofRole::Woven,
            server(),
            &shim_nonce,
            &woven_nonce,
            &woven
        ));
        assert!(!verify_proof(
            &secret,
            ProofRole::Woven,
            Uuid::nil(),
            &shim_nonce,
            &woven_nonce,
            &woven
        ));
        assert!(!verify_proof(
            &secret,
            ProofRole::Woven,
            server(),
            &woven_nonce,
            &shim_nonce,
            &woven
        ));
        let short = Hex(vec![1; 4]);
        let short_proof = proof(&secret, ProofRole::Woven, server(), &short, &woven_nonce);
        assert!(!verify_proof(
            &secret,
            ProofRole::Woven,
            server(),
            &short,
            &woven_nonce,
            &short_proof
        ));
    }

    #[test]
    fn hex_rejects_bad_digits_and_lengths() {
        assert!(Hex::try_from("0aFF".to_owned()).is_err());
        assert!(Hex::try_from("abc".to_owned()).is_err());
        assert!(Hex::try_from("zz".to_owned()).is_err());
        assert_eq!(
            Hex::try_from("00ff10".to_owned()).unwrap().as_bytes(),
            &[0, 255, 16]
        );
        assert!(Hex::try_from("00".repeat(129)).is_err());
    }

    #[test]
    fn json_text_len_matches_serde_json() {
        for text in [
            "plain",
            "tab\there",
            "quote\"back\\slash",
            "ctl\u{1}\u{1f}",
            "üñí",
            "\r\n\u{8}\u{c}",
        ] {
            let encoded = serde_json::to_string(text).unwrap();
            assert_eq!(json_text_len(text), encoded.len() - 2, "{text:?}");
        }
    }

    #[test]
    fn the_largest_console_line_fits_a_frame_with_its_estimate() {
        let line = ConsoleLine {
            seq: u64::MAX,
            stream: Stream::Err,
            at_ms: i64::MIN,
            text: "\u{1}".repeat(MAX_LINE_BYTES),
        };
        let estimate = console_line_frame_len(&line);
        let message = Message::ConsoleLines {
            from_seq: u64::MAX,
            lines: vec![line],
        };
        let encoded = encode(&message).unwrap();
        assert!(
            encoded.len() - 4 <= estimate + 100,
            "{} > {estimate}",
            encoded.len()
        );
    }

    #[test]
    fn stdin_lines_reject_breaks_nul_and_oversize() {
        assert!(valid_stdin_line("say hello"));
        assert!(valid_stdin_line(""));
        assert!(!valid_stdin_line("a\nb"));
        assert!(!valid_stdin_line("a\rb"));
        assert!(!valid_stdin_line("a\0b"));
        assert!(!valid_stdin_line(&"x".repeat(MAX_STDIN_BYTES + 1)));
    }

    #[test]
    fn exit_reasons_mark_requested_stops() {
        assert!(ExitReason::Stop.requested());
        assert!(ExitReason::Shutdown.requested());
        assert!(ExitReason::Killed.requested());
        assert!(!ExitReason::Exited.requested());
        assert!(!ExitReason::SpawnFailed.requested());
    }
}
