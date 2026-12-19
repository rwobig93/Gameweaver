//! Server query probes used to check game server readiness, health and player counts.
//!
//! - [`a2s`]: Valve A2S over UDP (INFO, PLAYER, RULES with challenge handling and
//!   multi-packet reassembly).
//! - [`minecraft`]: Minecraft Server List Ping (1.7 and newer) over TCP. The legacy
//!   pre-1.7 ping is not supported.
//!
//! Everything read from the network is untrusted: reads are bounded, lengths are checked and
//! malformed packets return an error instead of panicking. Clients only talk to loopback
//! addresses.

pub mod a2s;
pub mod minecraft;
pub mod reader;

use std::net::SocketAddr;
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub use reader::ReadError;

/// Default time to wait for one response.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(2);
/// Default number of resends after a timeout.
pub const DEFAULT_RETRIES: u32 = 2;

/// Query protocol a game server speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryProtocol {
    /// Valve A2S over UDP.
    A2s,
    /// Minecraft Server List Ping over TCP.
    Minecraft,
    /// No query; only process liveness is known.
    #[default]
    None,
}

/// How a game definition asks Woven to query a server.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct QuerySpec {
    /// Protocol to speak.
    #[serde(default)]
    pub protocol: QueryProtocol,
    /// Role of the port the query is sent to, as named in the game definition's ports.
    #[serde(default)]
    pub port_role: String,
}

/// Errors from a query.
#[derive(Debug, thiserror::Error)]
pub enum QueryError {
    /// The target is not a loopback address.
    #[error("query target {0} is not a loopback address")]
    NotLoopback(SocketAddr),
    /// Socket error.
    #[error("socket error: {0}")]
    Io(#[from] std::io::Error),
    /// No (complete) response within the timeout and retries.
    #[error("no response from the server")]
    Timeout,
    /// A packet could not be read.
    #[error("malformed packet: {0}")]
    Read(#[from] ReadError),
    /// A packet is structurally invalid.
    #[error("invalid packet: {0}")]
    Invalid(&'static str),
    /// A packet kind other than the expected one arrived.
    #[error("unexpected response kind {0:#04x}")]
    Unexpected(u8),
    /// A response is larger than the allowed size.
    #[error("response exceeds the size limit")]
    TooLarge,
    /// The feature is not supported (for example bzip2 split packets).
    #[error("unsupported: {0}")]
    Unsupported(&'static str),
    /// The status JSON is invalid.
    #[error("invalid status JSON: {0}")]
    Json(#[from] serde_json::Error),
}

/// Rejects every address that is not loopback.
pub(crate) fn ensure_loopback(addr: SocketAddr) -> Result<(), QueryError> {
    if addr.ip().is_loopback() {
        Ok(())
    } else {
        Err(QueryError::NotLoopback(addr))
    }
}

/// Entry points for fuzz targets: feed arbitrary bytes to every parser; they must never panic.
#[doc(hidden)]
pub mod fuzz {
    /// Exercises the A2S parsers and the split-packet reassembler.
    pub fn a2s_parse(data: &[u8]) {
        let _ = crate::a2s::parse_info(data);
        let _ = crate::a2s::parse_players(data);
        let _ = crate::a2s::parse_rules(data);
        let mut reassembler = crate::a2s::Reassembler::new();
        let _ = reassembler.push(data);
        let _ = reassembler.push(data);
    }

    /// Exercises the Server List Ping parsers.
    pub fn slp_parse(data: &[u8]) {
        let _ = crate::minecraft::parse_status_packet(data);
        let _ = crate::minecraft::parse_status_json(data);
        let _ = crate::minecraft::decode_varint(data);
    }
}
