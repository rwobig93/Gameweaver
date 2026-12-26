//! Property tests of client address resolution: range parsing against an independent mask
//! oracle, and forwarding headers that can never move the client address out of reach of a
//! peer that is not a trusted proxy.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use axum::http::{HeaderMap, HeaderName, HeaderValue};
use gw_server::client_ip::{ClientIpResolver, IpNet};
use proptest::prelude::*;

fn ip() -> impl Strategy<Value = IpAddr> {
    prop_oneof![
        any::<u32>().prop_map(|v| IpAddr::V4(Ipv4Addr::from(v))),
        any::<u128>().prop_map(|v| IpAddr::V6(Ipv6Addr::from(v))),
        // Addresses that stay in a few small ranges so containment is exercised.
        (0_u32..512).prop_map(|v| IpAddr::V4(Ipv4Addr::from(0x0a00_0000 + v))),
    ]
}

fn net() -> impl Strategy<Value = IpNet> {
    (ip(), any::<u8>()).prop_map(|(ip, prefix)| {
        let max = if ip.is_ipv4() { 32 } else { 128 };
        format!("{ip}/{}", prefix % (max + 1)).parse().unwrap()
    })
}

fn v4_contains(net: Ipv4Addr, prefix: u8, ip: Ipv4Addr) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(prefix))
    };
    u32::from(net) & mask == u32::from(ip) & mask
}

proptest! {
    #[test]
    fn arbitrary_text_never_panics_as_a_range(text in "\\PC{0,50}") {
        if let Ok(net) = text.parse::<IpNet>() {
            let max = if net.addr().is_ipv4() { 32 } else { 128 };
            prop_assert!(net.prefix() <= max);
        }
    }

    #[test]
    fn prefixes_past_the_address_length_are_refused(ip in ip(), prefix in 0_u16..1000) {
        let max = if ip.is_ipv4() { 32 } else { 128 };
        let text = format!("{ip}/{prefix}");
        prop_assert_eq!(text.parse::<IpNet>().is_ok(), prefix <= max);
    }

    #[test]
    fn display_round_trips_and_normalizing_is_stable(net in net()) {
        let printed = net.to_string();
        prop_assert_eq!(printed.parse::<IpNet>().unwrap(), net);
        let normal = net.normalized();
        prop_assert_eq!(normal.normalized(), normal);
        prop_assert_eq!(normal.to_string().parse::<IpNet>().unwrap().normalized(), normal);
        prop_assert!(net.contains(net.addr()));
        prop_assert!(normal.contains(normal.addr()));
        prop_assert!(net.covers(&net));
        prop_assert!(net.overlaps(&normal) && normal.overlaps(&net));
    }

    #[test]
    fn ipv4_containment_matches_a_mask_computation(net_v4 in any::<u32>(), prefix in 0_u8..=32, probe in any::<u32>(), near in any::<bool>()) {
        let net_ip = Ipv4Addr::from(net_v4);
        let probe_ip = Ipv4Addr::from(if near { net_v4 ^ (probe & 0xff) } else { probe });
        let net: IpNet = format!("{net_ip}/{prefix}").parse().unwrap();
        prop_assert_eq!(net.contains(IpAddr::V4(probe_ip)), v4_contains(net_ip, prefix, probe_ip));
        // An IPv4-mapped IPv6 peer is compared as IPv4.
        prop_assert_eq!(net.contains(IpAddr::V6(probe_ip.to_ipv6_mapped())), v4_contains(net_ip, prefix, probe_ip));
    }

    #[test]
    fn covering_implies_every_probe_inside_the_inner_range_is_inside_the_outer(outer in net(), inner in net(), probe in ip()) {
        if outer.covers(&inner) && inner.contains(probe) {
            prop_assert!(outer.contains(probe));
        }
        prop_assert_eq!(outer.overlaps(&inner), inner.overlaps(&outer));
    }
}

fn headers(name: &'static str, value: &str) -> Option<HeaderMap> {
    let mut map = HeaderMap::new();
    map.insert(
        HeaderName::from_static(name),
        HeaderValue::from_str(value).ok()?,
    );
    Some(map)
}

fn peer(ip: IpAddr) -> SocketAddr {
    SocketAddr::new(ip, 40000)
}

fn forwarded_name() -> impl Strategy<Value = &'static str> {
    proptest::sample::select(&["x-forwarded-for", "forwarded"][..])
}

proptest! {
    #[test]
    fn a_peer_outside_the_trusted_proxies_is_always_the_client(
        trusted in proptest::collection::vec(net(), 0..3),
        peer_ip in ip(),
        name in forwarded_name(),
        value in "[ -~]{0,80}",
    ) {
        let resolver = ClientIpResolver::new(trusted);
        let Some(map) = headers(name, &value) else { return Ok(()); };
        let resolved = resolver.resolve(peer(peer_ip), &map);
        if !resolver.is_trusted(peer_ip.to_canonical()) {
            prop_assert_eq!(resolved.addr, peer_ip.to_canonical());
            prop_assert_eq!(resolved.peer, peer_ip.to_canonical());
            prop_assert!(resolved.forwarded_header_present && resolved.proxy_misconfigured);
            prop_assert!(resolver.proxy_misconfigured());
        }
    }

    #[test]
    fn arbitrary_header_bytes_never_panic(
        trusted in proptest::collection::vec(net(), 0..3),
        peer_ip in ip(),
        name in forwarded_name(),
        value in proptest::collection::vec(any::<u8>(), 0..80),
    ) {
        let resolver = ClientIpResolver::new(trusted);
        let mut map = HeaderMap::new();
        if let Ok(value) = HeaderValue::from_bytes(&value) {
            map.insert(HeaderName::from_static(name), value);
        }
        let resolved = resolver.resolve(peer(peer_ip), &map);
        prop_assert_eq!(resolved.peer, peer_ip.to_canonical());
    }

    #[test]
    fn entries_a_client_prepends_never_change_the_resolved_address(
        proxies in proptest::collection::vec(any::<u8>(), 1..4),
        client in any::<u32>(),
        forged in proptest::collection::vec(ip(), 0..4),
        junk in proptest::collection::vec("[ -~]{0,12}", 0..3),
    ) {
        // Trusted proxies are 10.0.0.x; the client is any address outside 10.0.0.0/24.
        let client_ip = Ipv4Addr::from(client);
        prop_assume!(!v4_contains(Ipv4Addr::new(10, 0, 0, 0), 24, client_ip));
        let resolver = ClientIpResolver::new(vec!["10.0.0.0/24".parse().unwrap()]);
        let proxy_ips: Vec<String> = proxies.iter().map(|p| format!("10.0.0.{p}")).collect();
        let honest = format!("{client_ip}, {}", proxy_ips.join(", "));
        let mut prefix: Vec<String> = forged.iter().map(ToString::to_string).collect();
        prefix.extend(junk.iter().filter(|j| !j.contains(['\n', '\r'])).cloned());
        let hostile = if prefix.is_empty() { honest.clone() } else { format!("{}, {honest}", prefix.join(", ")) };
        let from = peer(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)));
        let expected = resolver.resolve(from, &headers("x-forwarded-for", &honest).unwrap());
        prop_assert_eq!(expected.addr, IpAddr::V4(client_ip));
        prop_assert!(!expected.proxy_misconfigured);
        let Some(map) = headers("x-forwarded-for", &hostile) else { return Ok(()); };
        prop_assert_eq!(resolver.resolve(from, &map).addr, IpAddr::V4(client_ip));
        // The same chain in a Forwarded header resolves the same way.
        let rfc: Vec<String> = hostile.split(',').map(|e| format!("for={}", e.trim())).collect();
        if let Some(map) = headers("forwarded", &rfc.join(", ")) {
            prop_assert_eq!(resolver.resolve(from, &map).addr, IpAddr::V4(client_ip));
        }
    }

    #[test]
    fn an_unparsable_entry_keeps_the_trusted_peer(proxies in 1_usize..3, junk in "[g-z]{1,6}") {
        let resolver = ClientIpResolver::new(vec!["10.0.0.0/24".parse().unwrap()]);
        let chain: Vec<String> = std::iter::once(junk).chain((0..proxies).map(|p| format!("10.0.0.{}", p + 2))).collect();
        let from = peer(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)));
        let resolved = resolver.resolve(from, &headers("x-forwarded-for", &chain.join(", ")).unwrap());
        prop_assert_eq!(resolved.addr, IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)));
    }
}
