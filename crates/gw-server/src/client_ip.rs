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
        let range = self.normalized();
        match (range.addr, ip.to_canonical()) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                mask_v4(range.prefix).is_some_and(|m| u32::from(net) & m == u32::from(ip) & m)
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                mask_v6(range.prefix).is_some_and(|m| u128::from(net) & m == u128::from(ip) & m)
            }
            _ => false,
        }
    }

    /// The network address as written, before [`Self::normalized`].
    pub fn addr(&self) -> IpAddr {
        self.addr
    }

    /// The prefix length.
    pub fn prefix(&self) -> u8 {
        self.prefix
    }

    /// The same range with host bits cleared, and an IPv4-mapped IPv6 range of /96 or longer
    /// written as IPv4 (`::ffff:192.0.2.0/120` becomes `192.0.2.0/24`), so equal ranges
    /// compare and print the same.
    #[must_use]
    pub fn normalized(self) -> Self {
        let (addr, prefix) = match self.addr {
            IpAddr::V6(v6) if self.prefix >= 96 && v6.to_ipv4_mapped().is_some() => {
                (v6.to_canonical(), self.prefix.saturating_sub(96))
            }
            other => (other, self.prefix),
        };
        let addr = match addr {
            IpAddr::V4(v4) => {
                IpAddr::V4(Ipv4Addr::from(u32::from(v4) & mask_v4(prefix).unwrap_or(0)))
            }
            IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from(
                u128::from(v6) & mask_v6(prefix).unwrap_or(0),
            )),
        };
        Self { addr, prefix }
    }

    /// The single-address range of `ip`, IPv4-mapped IPv6 written as IPv4.
    pub fn host(ip: IpAddr) -> Self {
        let addr = ip.to_canonical();
        let prefix = if addr.is_ipv4() { 32 } else { 128 };
        Self { addr, prefix }
    }

    /// The range of length `prefix` around `ip`, normalized; `None` when the prefix is longer
    /// than the address.
    pub fn with_prefix(ip: IpAddr, prefix: u8) -> Option<Self> {
        let max = if ip.is_ipv4() { 32 } else { 128 };
        (prefix <= max && !is_short_mapped(ip, prefix))
            .then(|| Self { addr: ip, prefix }.normalized())
    }

    /// Whether every address of `other` is inside this range.
    pub fn covers(&self, other: &Self) -> bool {
        let other = other.normalized();
        self.normalized().prefix <= other.prefix && self.contains(other.addr)
    }

    /// Whether the two ranges share an address.
    pub fn overlaps(&self, other: &Self) -> bool {
        self.covers(other) || other.covers(self)
    }
}

impl std::fmt::Display for IpNet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

/// An IPv4-mapped IPv6 address with a prefix shorter than 96 bits: such a range would be an IPv6
/// range, yet peers inside it are compared as IPv4, so it could never match its own address.
fn is_short_mapped(ip: IpAddr, prefix: u8) -> bool {
    matches!(ip, IpAddr::V6(v6) if v6.to_ipv4_mapped().is_some()) && prefix < 96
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
        if is_short_mapped(addr, prefix) {
            return Err(format!(
                "`{s}` is an IPv4-mapped IPv6 address with a prefix shorter than 96; write the IPv4 range instead"
            ));
        }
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

    #[test]
    fn unnormalized_mapped_range_still_matches() {
        let net: IpNet = "::ffff:192.0.2.0/120".parse().unwrap();
        assert!(net.contains(net.addr()));
        assert!(net.contains("192.0.2.9".parse().unwrap()));
        assert!(!net.contains("192.0.3.9".parse().unwrap()));
    }

    #[test]
    fn short_mapped_prefix_is_rejected() {
        for p in [0, 1, 8, 95] {
            assert!(
                format!("::ffff:19.22.1.0/{p}").parse::<IpNet>().is_err(),
                "/{p}"
            );
        }
        assert!(IpNet::with_prefix("::ffff:19.22.1.0".parse().unwrap(), 1).is_none());
    }

    #[test]
    fn parsable_ranges_contain_their_address_and_round_trip() {
        for text in [
            "::ffff:19.22.1.0/96",
            "::ffff:19.22.1.0/104",
            "::ffff:19.22.1.77/120",
            "::ffff:19.22.1.77/128",
            "::ffff:19.22.1.77",
            "19.22.1.77/0",
            "19.22.1.77/32",
            "::/0",
            "::1/128",
            "2001:db8::1234/64",
            "8000::/1",
        ] {
            let net: IpNet = text.parse().unwrap_or_else(|e| panic!("{text}: {e}"));
            assert!(net.contains(net.addr()), "{text}");
            assert_eq!(net.to_string().parse::<IpNet>().unwrap(), net, "{text}");
            let norm = net.normalized();
            assert!(norm.contains(norm.addr()), "{text}");
        }
        let mapped: IpNet = "::ffff:19.22.1.0/96".parse().unwrap();
        assert!(mapped.contains("19.22.200.1".parse().unwrap()));
        assert_eq!(mapped.normalized().to_string(), "0.0.0.0/0");
    }

    #[test]
    fn normalized_ranges_compare_equal() {
        let net = |s: &str| s.parse::<IpNet>().unwrap().normalized().to_string();
        assert_eq!(net("192.0.2.77/24"), "192.0.2.0/24");
        assert_eq!(net("::ffff:192.0.2.77/120"), "192.0.2.0/24");
        assert_eq!(net("::ffff:192.0.2.77"), "192.0.2.77/32");
        assert_eq!(net("2001:db8::1234/64"), "2001:db8::/64");
        assert_eq!(net("0.0.0.0/0"), "0.0.0.0/0");
        let mapped: IpNet = "::ffff:192.0.2.0/120"
            .parse::<IpNet>()
            .unwrap()
            .normalized();
        assert!(mapped.contains("192.0.2.5".parse().unwrap()));
        assert!(mapped.contains("::ffff:192.0.2.5".parse().unwrap()));
        assert_eq!(
            IpNet::host("::ffff:198.51.100.1".parse().unwrap()).to_string(),
            "198.51.100.1/32"
        );
    }

    #[test]
    fn covers_and_overlaps() {
        let net = |s: &str| s.parse::<IpNet>().unwrap();
        assert!(net("10.0.0.0/8").covers(&net("10.1.2.3/32")));
        assert!(!net("10.1.2.3/32").covers(&net("10.0.0.0/8")));
        assert!(net("10.1.2.3/32").overlaps(&net("10.0.0.0/8")));
        assert!(!net("10.0.0.0/8").overlaps(&net("192.0.2.0/24")));
        assert!(!net("::/0").covers(&net("192.0.2.1/32")));
    }
}
