#![no_main]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::http::{HeaderMap, HeaderName, HeaderValue};
use gw_server::client_ip::{ClientIpResolver, IpNet};
use libfuzzer_sys::fuzz_target;

// The first byte picks the header and whether the peer is a trusted proxy; the rest is the
// header value, or a range when it parses as text with a NUL in it.
fuzz_target!(|data: &[u8]| {
    let Some((&selector, rest)) = data.split_first() else {
        return;
    };
    if let Ok(text) = std::str::from_utf8(rest) {
        if let Ok(net) = text.parse::<IpNet>() {
            assert_eq!(
                net.to_string().parse::<IpNet>().expect("prints parsable"),
                net
            );
            assert!(net.contains(net.addr()));
        }
    }
    let resolver = ClientIpResolver::new(vec!["10.0.0.0/24".parse().expect("range")]);
    let trusted_peer = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
    let other_peer = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9));
    let peer = if selector & 1 == 0 {
        trusted_peer
    } else {
        other_peer
    };
    let name = if selector & 2 == 0 {
        "x-forwarded-for"
    } else {
        "forwarded"
    };
    let mut headers = HeaderMap::new();
    if let Ok(value) = HeaderValue::from_bytes(rest) {
        headers.insert(HeaderName::from_static(name), value);
    }
    let resolved = resolver.resolve(SocketAddr::new(peer, 4000), &headers);
    if !resolver.is_trusted(peer) {
        assert_eq!(
            resolved.addr, peer,
            "a forwarding header moved an untrusted peer"
        );
    }
});
