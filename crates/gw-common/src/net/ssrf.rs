//! Which addresses and URLs an outbound request may reach.
//!
//! Every address is put in one of three classes. Public addresses are always reachable.
//! Private addresses (loopback, RFC 1918, CGNAT, unique-local and site-local IPv6) are
//! reachable only through the admin allowlist. Forbidden addresses (unspecified,
//! link-local including cloud metadata, multicast, broadcast, documentation, benchmarking
//! and other reserved ranges) are never reachable. IPv6 forms that carry an IPv4 address
//! (IPv4-mapped, IPv4-compatible, NAT64 and 6to4) are judged by the embedded address.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, PoisonError, RwLock};

use reqwest::Url;

/// How an address may be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressClass {
    /// Globally routable; always allowed.
    Public,
    /// Local networks and loopback; allowed only for allowlisted hosts or ranges.
    Private,
    /// Never allowed, whatever the allowlist says.
    Forbidden,
}

/// Classify `ip`.
pub fn classify(ip: IpAddr) -> AddressClass {
    match ip {
        IpAddr::V4(v4) => classify_v4(v4),
        IpAddr::V6(v6) => classify_v6(v6),
    }
}

fn in_v4(ip: Ipv4Addr, net: [u8; 4], prefix: u32) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    u32::from(ip) & mask == u32::from(Ipv4Addr::from(net)) & mask
}

fn classify_v4(ip: Ipv4Addr) -> AddressClass {
    const FORBIDDEN: &[([u8; 4], u32)] = &[
        ([0, 0, 0, 0], 8),       // "this network", including the unspecified address
        ([169, 254, 0, 0], 16),  // link-local, cloud metadata services
        ([192, 0, 0, 0], 24),    // IETF protocol assignments
        ([192, 0, 2, 0], 24),    // documentation
        ([192, 88, 99, 0], 24),  // deprecated 6to4 relay anycast
        ([198, 18, 0, 0], 15),   // benchmarking
        ([198, 51, 100, 0], 24), // documentation
        ([203, 0, 113, 0], 24),  // documentation
        ([224, 0, 0, 0], 4),     // multicast
        ([240, 0, 0, 0], 4),     // reserved, including broadcast
    ];
    const PRIVATE: &[([u8; 4], u32)] = &[
        ([127, 0, 0, 0], 8),    // loopback
        ([10, 0, 0, 0], 8),     // RFC 1918
        ([172, 16, 0, 0], 12),  // RFC 1918
        ([192, 168, 0, 0], 16), // RFC 1918
        ([100, 64, 0, 0], 10),  // carrier-grade NAT, also overlay networks
    ];
    if FORBIDDEN.iter().any(|(net, p)| in_v4(ip, *net, *p)) {
        AddressClass::Forbidden
    } else if PRIVATE.iter().any(|(net, p)| in_v4(ip, *net, *p)) {
        AddressClass::Private
    } else {
        AddressClass::Public
    }
}

fn in_v6(ip: Ipv6Addr, net: Ipv6Addr, prefix: u32) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u128::MAX << (128 - prefix)
    };
    u128::from(ip) & mask == u128::from(net) & mask
}

fn v6(segments: [u16; 8]) -> Ipv6Addr {
    Ipv6Addr::from(segments)
}

/// The IPv4 address an IPv6 address carries, for the forms that route to it.
fn embedded_v4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let bits = u128::from(ip);
    // Truncation keeps the low 32 bits, where these forms put the IPv4 address.
    #[allow(clippy::cast_possible_truncation)]
    let low = Ipv4Addr::from(bits as u32);
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return Some(mapped);
    }
    // IPv4-compatible (deprecated) `::a.b.c.d`, apart from `::` and `::1`.
    if bits >> 32 == 0 && bits > 1 {
        return Some(low);
    }
    // NAT64 well-known prefix. The local-use `64:ff9b:1::/48` has no fixed embedding and is
    // forbidden outright.
    if in_v6(ip, v6([0x64, 0xff9b, 0, 0, 0, 0, 0, 0]), 96) {
        return Some(low);
    }
    // 6to4 `2002:aabb:ccdd::/48`.
    if in_v6(ip, v6([0x2002, 0, 0, 0, 0, 0, 0, 0]), 16) {
        let [_, hi, lo, ..] = ip.segments();
        return Some(Ipv4Addr::from((u32::from(hi) << 16) | u32::from(lo)));
    }
    None
}

fn classify_v6(ip: Ipv6Addr) -> AddressClass {
    const FORBIDDEN: &[([u16; 8], u32)] = &[
        ([0xfe80, 0, 0, 0, 0, 0, 0, 0], 10),     // link-local
        ([0xff00, 0, 0, 0, 0, 0, 0, 0], 8),      // multicast
        ([0x2001, 0xdb8, 0, 0, 0, 0, 0, 0], 32), // documentation
        ([0x3fff, 0, 0, 0, 0, 0, 0, 0], 20),     // documentation
        ([0x2001, 0, 0, 0, 0, 0, 0, 0], 23),     // IETF protocol assignments, Teredo
        ([0x0100, 0, 0, 0, 0, 0, 0, 0], 64),     // discard-only
        ([0x64, 0xff9b, 1, 0, 0, 0, 0, 0], 48),  // local-use NAT64 (RFC 8215)
    ];
    const PRIVATE: &[([u16; 8], u32)] = &[
        ([0xfc00, 0, 0, 0, 0, 0, 0, 0], 7),  // unique local
        ([0xfec0, 0, 0, 0, 0, 0, 0, 0], 10), // deprecated site-local
    ];
    if ip.is_unspecified() {
        return AddressClass::Forbidden;
    }
    if ip.is_loopback() {
        return AddressClass::Private;
    }
    if let Some(v4) = embedded_v4(ip) {
        return classify_v4(v4);
    }
    if FORBIDDEN.iter().any(|(net, p)| in_v6(ip, v6(*net), *p)) {
        AddressClass::Forbidden
    } else if PRIVATE.iter().any(|(net, p)| in_v6(ip, v6(*net), *p)) {
        AddressClass::Private
    } else if in_v6(ip, v6([0x2000, 0, 0, 0, 0, 0, 0, 0]), 3) {
        AddressClass::Public
    } else {
        // Everything outside global unicast is reserved.
        AddressClass::Forbidden
    }
}

/// A refused destination. The text names the rule, never a credential or full URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocked(pub String);

impl fmt::Display for Blocked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "destination refused: {}", self.0)
    }
}

impl std::error::Error for Blocked {}

/// An address range of the allowlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Range {
    addr: IpAddr,
    prefix: u32,
}

impl Range {
    fn contains(self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => in_v4(ip, net.octets(), self.prefix),
            (IpAddr::V6(net), IpAddr::V6(ip)) => in_v6(ip, net, self.prefix),
            _ => false,
        }
    }
}

/// Hosts and ranges an admin allowed to be private (`net.allowed_private_hosts`).
///
/// Entries are host names (`idp.lan`), wildcard suffixes (`*.lan`), addresses (`10.0.0.5`,
/// `[fd00::5]`) or ranges (`10.0.0.0/8`). A listed host may resolve to private addresses
/// and may use plain `http`; a listed address or range may be contacted directly. Nothing
/// on the list makes a forbidden address reachable.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostAllowlist {
    hosts: Vec<String>,
    suffixes: Vec<String>,
    ranges: Vec<Range>,
}

impl HostAllowlist {
    /// The allowlist of `entries`; entries that are neither host names, addresses nor
    /// ranges are ignored and returned in the second value.
    pub fn parse<S: AsRef<str>>(entries: &[S]) -> (Self, Vec<String>) {
        let mut list = Self::default();
        let mut ignored = Vec::new();
        for entry in entries {
            let raw = entry.as_ref().trim();
            let text = raw.to_ascii_lowercase();
            if let Some(range) = parse_range(&text) {
                list.ranges.push(range);
            } else if let Some(suffix) = text.strip_prefix("*.")
                && valid_host_name(suffix)
            {
                list.suffixes.push(format!(".{suffix}"));
            } else if valid_host_name(&text) {
                list.hosts.push(text);
            } else {
                ignored.push(raw.to_owned());
            }
        }
        (list, ignored)
    }

    /// Whether the host name is listed by name or wildcard.
    pub fn host_listed(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.hosts.contains(&host)
            || self
                .suffixes
                .iter()
                .any(|s| host.ends_with(s.as_str()) && host.len() > s.len())
    }

    /// Whether `ip` lies in a listed address or range.
    pub fn ip_listed(&self, ip: IpAddr) -> bool {
        self.ranges.iter().any(|r| r.contains(ip))
    }

    /// Accept `ip` when it is public, or private and `listed`: the host name was listed for a
    /// resolved address, or the address itself for an IP-literal URL. Address entries never
    /// cover what a host name resolves to, so a hostile DNS answer cannot borrow them.
    pub fn vet(&self, ip: IpAddr, listed: bool) -> Result<(), Blocked> {
        match classify(ip) {
            AddressClass::Public => Ok(()),
            AddressClass::Private if listed => Ok(()),
            AddressClass::Private => Err(Blocked(format!(
                "{ip} is a private address; add the host to net.allowed_private_hosts to allow it"
            ))),
            AddressClass::Forbidden => Err(Blocked(format!(
                "{ip} is a reserved, link-local or unspecified address"
            ))),
        }
    }
}

fn valid_host_name(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 253
        && text.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        && text.parse::<IpAddr>().is_err()
}

fn parse_range(text: &str) -> Option<Range> {
    let (addr, prefix) = match text.split_once('/') {
        Some((addr, prefix)) => (addr, Some(prefix.parse::<u32>().ok()?)),
        None => (text, None),
    };
    let addr = addr.trim_start_matches('[').trim_end_matches(']');
    let addr: IpAddr = addr.parse().ok()?;
    let max = if addr.is_ipv4() { 32 } else { 128 };
    let prefix = prefix.unwrap_or(max);
    (prefix <= max).then_some(Range { addr, prefix })
}

/// An allowlist shared between a client and whoever keeps it current, such as the server
/// applying `net.allowed_private_hosts` changes. Cheap to clone.
#[derive(Debug, Clone, Default)]
pub struct SharedAllowlist(Arc<RwLock<Arc<HostAllowlist>>>);

impl SharedAllowlist {
    /// A handle starting with `list`.
    pub fn new(list: HostAllowlist) -> Self {
        Self(Arc::new(RwLock::new(Arc::new(list))))
    }

    /// The current list.
    pub fn get(&self) -> Arc<HostAllowlist> {
        Arc::clone(&self.0.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Replace the list; requests started afterwards use it.
    pub fn set(&self, list: HostAllowlist) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(list);
    }
}

/// Host names a caller restricts its requests to, such as a game's download hosts.
/// Entries are host names or `*.suffix` wildcards, compared case-insensitively.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallerHosts(Vec<String>);

impl CallerHosts {
    /// The set of `hosts`.
    pub fn new<S: AsRef<str>>(hosts: &[S]) -> Self {
        Self(
            hosts
                .iter()
                .map(|h| h.as_ref().trim().trim_end_matches('.').to_ascii_lowercase())
                .filter(|h| !h.is_empty())
                .collect(),
        )
    }

    /// Whether `host` is in the set.
    pub fn contains(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.0.iter().any(|entry| match entry.strip_prefix("*.") {
            Some(suffix) => {
                host.len() > suffix.len() + 1
                    && host.ends_with(suffix)
                    && host.as_bytes()[host.len() - suffix.len() - 1] == b'.'
            }
            None => *entry == host,
        })
    }
}

/// The address a URL host names directly, if it is an IP literal. The URL parser has
/// already normalised the host, so forms such as `0x7f.1` arrive as `127.0.0.1`.
fn literal(url: &Url) -> Option<IpAddr> {
    url.host_str()?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse()
        .ok()
}

/// Check a URL before a request or redirect hop: `https` (or `http` for an allowlisted
/// host or address), no credentials, a host in `caller` when given, and an IP-literal host
/// judged like a resolved address. Host names are resolved and vetted at connect time.
pub fn check_url(
    url: &Url,
    allow: &HostAllowlist,
    caller: Option<&CallerHosts>,
) -> Result<(), Blocked> {
    let host = url
        .host_str()
        .ok_or_else(|| Blocked("the URL has no host".into()))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Blocked("URLs with credentials are not allowed".into()));
    }
    let ip = literal(url);
    let listed = match ip {
        Some(ip) => allow.ip_listed(ip),
        None => allow.host_listed(host),
    };
    match url.scheme() {
        "https" => {}
        "http" if listed => {}
        "http" => {
            return Err(Blocked(
                "plain http is allowed only for hosts in net.allowed_private_hosts".into(),
            ));
        }
        _ => return Err(Blocked("only https URLs are allowed".into())),
    }
    if let Some(caller) = caller
        && !caller.contains(host.trim_start_matches('[').trim_end_matches(']'))
    {
        return Err(Blocked(format!("{host} is not an allowed host here")));
    }
    if let Some(ip) = ip {
        allow.vet(ip, listed)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn addresses_are_classified() {
        use AddressClass::{Forbidden, Private, Public};
        for (text, class) in [
            ("8.8.8.8", Public),
            ("1.1.1.1", Public),
            ("0.0.0.0", Forbidden),
            ("0.1.2.3", Forbidden),
            ("127.0.0.1", Private),
            ("127.255.0.9", Private),
            ("10.1.2.3", Private),
            ("172.16.0.1", Private),
            ("172.31.255.255", Private),
            ("172.32.0.1", Public),
            ("192.168.1.1", Private),
            ("100.64.0.1", Private),
            ("100.128.0.1", Public),
            ("169.254.169.254", Forbidden),
            ("192.0.2.1", Forbidden),
            ("198.18.0.1", Forbidden),
            ("224.0.0.1", Forbidden),
            ("255.255.255.255", Forbidden),
            ("::", Forbidden),
            ("::1", Private),
            ("::ffff:127.0.0.1", Private),
            ("::ffff:169.254.169.254", Forbidden),
            ("::ffff:8.8.8.8", Public),
            ("::127.0.0.1", Private),
            ("64:ff9b::a9fe:a9fe", Forbidden),
            ("64:ff9b::808:808", Public),
            ("64:ff9b:1::808:808", Forbidden),
            ("64:ff9b:1::a00:1", Forbidden),
            ("64:ff9b:1:ffff::1", Forbidden),
            ("2002:a9fe:a9fe::1", Forbidden),
            ("2002:0a00:0001::1", Private),
            ("fc00::1", Private),
            ("fd12:3456::1", Private),
            ("fec0::1", Private),
            ("fe80::1", Forbidden),
            ("ff02::1", Forbidden),
            ("2001:db8::1", Forbidden),
            ("2001::1", Forbidden),
            ("2606:4700::1111", Public),
            ("4000::1", Forbidden),
        ] {
            assert_eq!(classify(ip(text)), class, "{text}");
        }
    }

    #[test]
    fn the_allowlist_never_opens_forbidden_addresses() {
        let (list, ignored) = HostAllowlist::parse(&[
            "idp.lan",
            "*.corp.example",
            "10.0.0.0/8",
            "[fd00::5]",
            "0.0.0.0",
            "169.254.169.254",
            "::",
            "bad host!",
        ]);
        assert_eq!(ignored, vec!["bad host!".to_owned()]);
        assert!(list.host_listed("IDP.lan"));
        assert!(list.host_listed("a.corp.example"));
        assert!(!list.host_listed("corp.example"));
        assert!(!list.host_listed("evil-idp.lan"));
        assert!(
            list.vet(ip("10.9.9.9"), list.ip_listed(ip("10.9.9.9")))
                .is_ok()
        );
        assert!(list.vet(ip("10.9.9.9"), false).is_err());
        assert!(list.vet(ip("192.168.1.1"), false).is_err());
        assert!(list.vet(ip("192.168.1.1"), true).is_ok());
        assert!(
            list.vet(ip("fd00::5"), list.ip_listed(ip("fd00::5")))
                .is_ok()
        );
        for forbidden in ["0.0.0.0", "169.254.169.254", "::", "fe80::1"] {
            assert!(list.vet(ip(forbidden), true).is_err(), "{forbidden}");
        }
    }

    #[test]
    fn urls_are_checked_before_any_connection() {
        let (list, _) = HostAllowlist::parse(&["idp.lan", "10.0.0.7", "127.0.0.1"]);
        let check = |url: &str| check_url(&Url::parse(url).unwrap(), &list, None);
        assert!(check("https://accounts.example.com/x").is_ok());
        assert!(check("http://accounts.example.com/x").is_err());
        assert!(check("http://idp.lan:9000/x").is_ok());
        assert!(check("http://10.0.0.7/x").is_ok());
        assert!(check("https://10.0.0.8/x").is_err());
        assert!(check("ftp://idp.lan/x").is_err());
        assert!(check("https://user:pw@accounts.example.com/").is_err());
        for literal in [
            "https://0.0.0.0/",
            "https://100.64.0.1/",
            "https://[::ffff:127.0.0.1]/",
            "https://[fc00::1]/",
            "https://[::]/",
            "https://169.254.169.254/",
        ] {
            assert!(check(literal).is_err(), "{literal}");
        }
        let caller = CallerHosts::new(&["downloads.example.com", "*.cdn.example"]);
        let with = |url: &str| check_url(&Url::parse(url).unwrap(), &list, Some(&caller));
        assert!(with("https://downloads.example.com/a").is_ok());
        assert!(with("https://eu.cdn.example/a").is_ok());
        assert!(with("https://cdn.example/a").is_err());
        assert!(with("https://evil.example/a").is_err());
    }
}
