//! Client address resolution shared by throttling, audit and IP rules.
//!
//! The socket peer is the client unless the peer is a configured trusted proxy, in which case the
//! right-most forwarded address that is not itself a trusted proxy is used.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::str::FromStr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, FromRef, FromRequestParts};
use axum::http::header::{FORWARDED, HeaderMap};
use axum::http::request::Parts;
use serde::{Deserialize, Deserializer};

use crate::app::AppState;
use crate::error::ApiError;

const X_FORWARDED_FOR: &str = "x-forwarded-for";
const WARN_INTERVAL: Duration = Duration::from_secs(60);

/// An IP address or CIDR range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpNet {
    addr: IpAddr,
    prefix: u8,
}

impl IpNet {
    /// Whether `ip` falls inside the range; IPv4-mapped IPv6 addresses compare as IPv4.
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip.to_canonical()) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                mask_v4(self.prefix).is_some_and(|m| u32::from(net) & m == u32::from(ip) & m)
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                mask_v6(self.prefix).is_some_and(|m| u128::from(net) & m == u128::from(ip) & m)
            }
            _ => false,
        }
    }
}

fn mask_v4(prefix: u8) -> Option<u32> {
    (prefix <= 32).then(|| u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0))
}

fn mask_v6(prefix: u8) -> Option<u128> {
    (prefix <= 128).then(|| u128::MAX.checked_shl(128 - u32::from(prefix)).unwrap_or(0))
}

impl FromStr for IpNet {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (addr, prefix) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (s, None),
        };
        let addr: IpAddr = addr
            .trim()
            .parse()
            .map_err(|_| format!("`{s}` is not an IP address or CIDR range"))?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            Some(p) => p
                .trim()
                .parse::<u8>()
                .ok()
                .filter(|p| *p <= max)
                .ok_or_else(|| format!("`{s}` has an invalid prefix length"))?,
            None => max,
        };
        Ok(Self { addr, prefix })
    }
}

impl<'de> Deserialize<'de> for IpNet {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// The resolved client of one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientIp {
    /// The client address after proxy resolution.
    pub addr: IpAddr,
    /// The socket peer that opened the connection.
    pub peer: IpAddr,
    /// A `Forwarded` or `X-Forwarded-For` header was present, trusted or not.
    pub forwarded_header_present: bool,
    /// The header came from a peer outside the trusted proxies and was ignored.
    pub proxy_misconfigured: bool,
}

/// Resolves [`ClientIp`] values and remembers whether a proxy misconfiguration was seen.
#[derive(Debug)]
pub struct ClientIpResolver {
    trusted: Vec<IpNet>,
    misconfigured: AtomicBool,
    last_warning: Mutex<Option<Instant>>,
}

impl ClientIpResolver {
    /// Create a resolver trusting forwarded headers from `trusted` peers only.
    pub fn new(trusted: Vec<IpNet>) -> Self {
        Self {
            trusted,
            misconfigured: AtomicBool::new(false),
            last_warning: Mutex::new(None),
        }
    }

    /// Whether an untrusted peer has sent forwarding headers since start-up.
    pub fn proxy_misconfigured(&self) -> bool {
        self.misconfigured.load(Ordering::Relaxed)
    }

    /// Whether `ip` is a configured trusted proxy.
    pub fn is_trusted(&self, ip: IpAddr) -> bool {
        self.trusted.iter().any(|net| net.contains(ip))
    }

    /// Resolve the client for a connection from `peer` carrying `headers`.
    pub fn resolve(&self, peer: SocketAddr, headers: &HeaderMap) -> ClientIp {
        let peer_ip = peer.ip().to_canonical();
        let forwarded = forwarded_entries(headers);
        let present = forwarded.is_some();
        let mut result = ClientIp {
            addr: peer_ip,
            peer: peer_ip,
            forwarded_header_present: present,
            proxy_misconfigured: false,
        };
        let Some(entries) = forwarded else {
            return result;
        };
        if !self.is_trusted(peer_ip) {
            result.proxy_misconfigured = true;
            self.misconfigured.store(true, Ordering::Relaxed);
            self.warn_misconfigured(peer_ip);
            return result;
        }
        // Walk from the proxy side: the first address that is not a trusted proxy is the client.
        // An unparsable entry makes the chain untrustworthy, so the peer is kept.
        for entry in entries.iter().rev() {
            match entry {
                Some(ip) if self.is_trusted(*ip) => {}
                Some(ip) => {
                    result.addr = *ip;
                    return result;
                }
                None => return result,
            }
        }
        if let Some(Some(first)) = entries.first() {
            result.addr = *first;
        }
        result
    }

    fn warn_misconfigured(&self, peer: IpAddr) {
        let Ok(mut last) = self.last_warning.lock() else {
            return;
        };
        let now = Instant::now();
        if last.is_none_or(|t| now.duration_since(t) >= WARN_INTERVAL) {
            *last = Some(now);
            tracing::warn!(
                %peer,
                "forwarding headers from a peer outside http.trusted_proxies were ignored; add the proxy to http.trusted_proxies if it is yours"
            );
        }
    }
}

/// Forwarded addresses in header order (`None` for an unparsable entry), or `None` when no
/// forwarding header is present. `X-Forwarded-For` wins over `Forwarded`.
fn forwarded_entries(headers: &HeaderMap) -> Option<Vec<Option<IpAddr>>> {
    let xff: Vec<&str> = headers
        .get_all(X_FORWARDED_FOR)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    if headers.contains_key(X_FORWARDED_FOR) {
        let entries = xff
            .iter()
            .flat_map(|v| v.split(','))
            .map(|e| parse_node(e.trim()))
            .collect();
        return Some(entries);
    }
    if headers.contains_key(FORWARDED) {
        let entries = headers
            .get_all(FORWARDED)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .filter_map(|element| {
                element.split(';').find_map(|pair| {
                    let (k, v) = pair.split_once('=')?;
                    k.trim()
                        .eq_ignore_ascii_case("for")
                        .then(|| parse_node(v.trim()))
                })
            })
            .collect();
        return Some(entries);
    }
    None
}

/// Parse a forwarded node: `1.2.3.4`, `1.2.3.4:80`, `"[::1]:80"`, `[::1]` or `::1`.
fn parse_node(raw: &str) -> Option<IpAddr> {
    let s = raw.trim_matches('"');
    if let Ok(ip) = s.parse::<IpAddr>() {
        return Some(ip);
    }
    if let Ok(sock) = s.parse::<SocketAddr>() {
        return Some(sock.ip());
    }
    s.strip_prefix('[')
        .and_then(|r| r.split_once(']'))
        .and_then(|(ip, _)| ip.parse::<Ipv6Addr>().ok())
        .map(IpAddr::V6)
        .or_else(|| {
            s.rsplit_once(':')
                .and_then(|(ip, _)| ip.parse::<Ipv4Addr>().ok())
                .map(IpAddr::V4)
        })
}

impl<S> FromRequestParts<S> for ClientIp
where
    S: Send + Sync,
    AppState: FromRef<S>,
{
    type Rejection = ApiError;

    fn from_request_parts(
        parts: &mut Parts,
        state: &S,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        std::future::ready((|| {
            let app = AppState::from_ref(state);
            let ConnectInfo(peer) = parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .copied()
                .ok_or_else(|| ApiError::internal(anyhow::anyhow!("peer address unavailable")))?;
            Ok(app.client_ip.resolve(peer, &parts.headers))
        })())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn resolver(trusted: &[&str]) -> ClientIpResolver {
        ClientIpResolver::new(trusted.iter().map(|t| t.parse().unwrap()).collect())
    }

    fn peer(ip: &str) -> SocketAddr {
        SocketAddr::new(ip.parse().unwrap(), 50000)
    }

    fn headers(name: &'static str, value: &'static str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(name, HeaderValue::from_static(value));
        h
    }

    #[test]
    fn no_header_uses_peer() {
        let ip = resolver(&["10.0.0.0/8"]).resolve(peer("203.0.113.9"), &HeaderMap::new());
        assert_eq!(ip.addr, "203.0.113.9".parse::<IpAddr>().unwrap());
        assert!(!ip.forwarded_header_present && !ip.proxy_misconfigured);
    }

    #[test]
    fn trusted_proxy_xff_uses_rightmost_untrusted() {
        let r = resolver(&["10.0.0.0/8"]);
        let h = headers("x-forwarded-for", "198.51.100.1, 203.0.113.7, 10.1.1.1");
        let ip = r.resolve(peer("10.0.0.5"), &h);
        assert_eq!(ip.addr, "203.0.113.7".parse::<IpAddr>().unwrap());
        assert!(ip.forwarded_header_present && !ip.proxy_misconfigured);
        assert!(!r.proxy_misconfigured());
    }

    #[test]
    fn untrusted_peer_header_is_ignored_and_flagged() {
        let r = resolver(&["10.0.0.0/8"]);
        let h = headers("x-forwarded-for", "198.51.100.1");
        let ip = r.resolve(peer("203.0.113.9"), &h);
        assert_eq!(ip.addr, "203.0.113.9".parse::<IpAddr>().unwrap());
        assert!(ip.forwarded_header_present && ip.proxy_misconfigured);
        assert!(r.proxy_misconfigured());
    }

    #[test]
    fn loopback_peer_reports_forwarded_header_present() {
        let r = resolver(&["127.0.0.1"]);
        let h = headers("x-forwarded-for", "198.51.100.1");
        let ip = r.resolve(peer("127.0.0.1"), &h);
        assert!(ip.forwarded_header_present);
        assert_eq!(ip.addr, "198.51.100.1".parse::<IpAddr>().unwrap());
        assert!(ip.peer.is_loopback());
    }

    #[test]
    fn forwarded_header_is_parsed() {
        let r = resolver(&["10.0.0.0/8"]);
        let h = headers(
            "forwarded",
            "for=\"[2001:db8::1]:4711\";proto=https, for=10.2.2.2",
        );
        let ip = r.resolve(peer("10.0.0.5"), &h);
        assert_eq!(ip.addr, "2001:db8::1".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn unparsable_chain_keeps_peer() {
        let r = resolver(&["10.0.0.0/8"]);
        let h = headers("x-forwarded-for", "198.51.100.1, garbage");
        let ip = r.resolve(peer("10.0.0.5"), &h);
        assert_eq!(ip.addr, "10.0.0.5".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn cidr_parsing() {
        assert!("10.0.0.0/33".parse::<IpNet>().is_err());
        assert!("nope".parse::<IpNet>().is_err());
        let net: IpNet = "192.168.0.0/16".parse().unwrap();
        assert!(net.contains("192.168.4.4".parse().unwrap()));
        assert!(!net.contains("192.169.0.1".parse().unwrap()));
        let all: IpNet = "0.0.0.0/0".parse().unwrap();
        assert!(all.contains("8.8.8.8".parse().unwrap()));
    }
}
