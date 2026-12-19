//! Minecraft Server List Ping (1.7 and newer) over TCP.
//!
//! Sends a handshake and a status request and parses the JSON status. The legacy ping used
//! before 1.7 is not supported.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::reader::Reader;
use crate::{DEFAULT_TIMEOUT, QueryError, ensure_loopback};

/// Largest status packet accepted (a favicon makes the JSON large).
pub const MAX_PACKET: usize = 256 * 1024;
/// Longest description text kept.
const MAX_DESCRIPTION: usize = 512;
/// Deepest nesting followed while extracting the description.
const MAX_DEPTH: usize = 8;

/// Parsed status response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// Version name, such as `1.21.4`.
    pub version: String,
    /// Protocol number.
    pub protocol: i64,
    /// Players online.
    pub players_online: u32,
    /// Player slots.
    pub players_max: u32,
    /// Names of the sampled players, when the server lists them.
    pub sample: Vec<String>,
    /// Message of the day as plain text.
    pub description: String,
    /// Round trip of the status request; zero from the parse functions.
    pub latency: Duration,
}

/// Encodes a `VarInt`.
pub fn encode_varint(value: i32) -> Vec<u8> {
    let mut v = value.cast_unsigned();
    let mut out = Vec::with_capacity(5);
    loop {
        let byte = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            return out;
        }
        out.push(byte | 0x80);
    }
}

/// Decodes a `VarInt` from the start of `data`, returning the value and the bytes used.
/// A `VarInt` longer than 5 bytes or with bits beyond 32 is rejected.
pub fn decode_varint(data: &[u8]) -> Result<(i32, usize), QueryError> {
    let mut value: u32 = 0;
    for (i, &byte) in data.iter().take(5).enumerate() {
        let bits = u32::from(byte & 0x7F);
        if i == 4 && bits > 0x0F {
            return Err(QueryError::Invalid("VarInt too large"));
        }
        value |= bits << (7 * i);
        if byte & 0x80 == 0 {
            return Ok((value.cast_signed(), i + 1));
        }
    }
    if data.len() >= 5 {
        Err(QueryError::Invalid("VarInt too long"))
    } else {
        Err(QueryError::Read(crate::ReadError::Truncated))
    }
}

/// Parses a status packet body (packet id, then the length-prefixed JSON string).
pub fn parse_status_packet(body: &[u8]) -> Result<Status, QueryError> {
    let (id, used) = decode_varint(body)?;
    if id != 0 {
        return Err(QueryError::Invalid("unexpected packet id"));
    }
    let rest = &body[used..];
    let (len, used) = decode_varint(rest)?;
    let len = usize::try_from(len).map_err(|_| QueryError::Invalid("negative string length"))?;
    let json = Reader::new(&rest[used..]).bytes(len)?;
    parse_status_json(json)
}

/// Parses the status JSON.
pub fn parse_status_json(json: &[u8]) -> Result<Status, QueryError> {
    let value: Value = serde_json::from_slice(json)?;
    let count = |v: Option<&Value>| {
        v.and_then(Value::as_u64)
            .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX))
    };
    let version = value.get("version");
    let players = value.get("players");
    let sample = players
        .and_then(|p| p.get("sample"))
        .and_then(Value::as_array)
        .map_or_default(|list| {
            list.iter()
                .filter_map(|p| p.get("name").and_then(Value::as_str))
                .take(64)
                .map(|n| clean(n, 64))
                .collect()
        });
    let mut description = String::new();
    if let Some(d) = value.get("description") {
        collect_text(d, 0, &mut description);
    }
    Ok(Status {
        version: version
            .and_then(|v| v.get("name"))
            .and_then(Value::as_str)
            .map_or_default(|s| clean(s, 64)),
        protocol: version
            .and_then(|v| v.get("protocol"))
            .and_then(Value::as_i64)
            .unwrap_or(0),
        players_online: count(players.and_then(|p| p.get("online"))),
        players_max: count(players.and_then(|p| p.get("max"))),
        sample,
        description: clean(&description, MAX_DESCRIPTION),
        latency: Duration::ZERO,
    })
}

/// Appends the plain text of a chat component (string, object or array).
fn collect_text(value: &Value, depth: usize, out: &mut String) {
    if depth > MAX_DEPTH || out.len() > MAX_DESCRIPTION * 4 {
        return;
    }
    match value {
        Value::String(s) => out.push_str(s),
        Value::Array(items) => {
            for item in items.iter().take(64) {
                collect_text(item, depth + 1, out);
            }
        }
        Value::Object(map) => {
            if let Some(Value::String(text)) = map.get("text") {
                out.push_str(text);
            }
            if let Some(extra) = map.get("extra") {
                collect_text(extra, depth + 1, out);
            }
        }
        _ => {}
    }
}

/// Removes formatting codes and control characters and limits the length in characters.
fn clean(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{a7}' {
            chars.next();
        } else if !c.is_control() || c == ' ' {
            out.push(c);
        } else if c == '\n' {
            out.push(' ');
        }
        if out.chars().count() >= max {
            break;
        }
    }
    out.trim().to_owned()
}

fn packet(id: i32, payload: &[u8]) -> Vec<u8> {
    let mut body = encode_varint(id);
    body.extend_from_slice(payload);
    let mut out = encode_varint(i32::try_from(body.len()).unwrap_or(i32::MAX));
    out.extend_from_slice(&body);
    out
}

/// A Server List Ping client for one server address.
#[derive(Debug, Clone)]
pub struct MinecraftClient {
    addr: SocketAddr,
    timeout: Duration,
}

impl MinecraftClient {
    /// A client for `addr`, which must be a loopback address.
    pub fn new(addr: SocketAddr) -> Result<Self, QueryError> {
        ensure_loopback(addr)?;
        Ok(Self {
            addr,
            timeout: DEFAULT_TIMEOUT,
        })
    }

    /// Sets the timeout for the whole exchange.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Queries the server status.
    pub async fn status(&self) -> Result<Status, QueryError> {
        timeout(self.timeout, self.status_inner())
            .await
            .map_err(|_| QueryError::Timeout)?
    }

    async fn status_inner(&self) -> Result<Status, QueryError> {
        let mut stream = TcpStream::connect(self.addr).await?;
        let host = self.addr.ip().to_string();
        let mut handshake = encode_varint(-1);
        handshake.extend(encode_varint(i32::try_from(host.len()).unwrap_or(0)));
        handshake.extend_from_slice(host.as_bytes());
        handshake.extend_from_slice(&self.addr.port().to_be_bytes());
        handshake.extend(encode_varint(1));
        let mut request = packet(0, &handshake);
        request.extend(packet(0, &[]));
        let started = Instant::now();
        stream.write_all(&request).await?;

        let mut length: u32 = 0;
        let mut size = 0usize;
        for i in 0..5 {
            let byte = stream.read_u8().await?;
            if i == 4 && byte & 0x7F > 0x0F {
                return Err(QueryError::Invalid("VarInt too large"));
            }
            length |= u32::from(byte & 0x7F) << (7 * i);
            if byte & 0x80 == 0 {
                size = length as usize;
                break;
            }
            if i == 4 {
                return Err(QueryError::Invalid("VarInt too long"));
            }
        }
        if size == 0 {
            return Err(QueryError::Invalid("empty packet"));
        }
        if size > MAX_PACKET {
            return Err(QueryError::TooLarge);
        }
        let mut body = vec![0u8; size];
        stream.read_exact(&mut body).await?;
        let latency = started.elapsed();
        let mut status = parse_status_packet(&body)?;
        status.latency = latency;
        Ok(status)
    }
}
