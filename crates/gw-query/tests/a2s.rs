//! A2S parsing against packet fixtures and the client against a local UDP responder.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::time::Duration;

use gw_query::QueryError;
use gw_query::a2s::{
    A2sClient, Environment, Reassembler, ServerType, parse_info, parse_players, parse_rules,
};
use tokio::net::UdpSocket;

fn header(kind: u8) -> Vec<u8> {
    let mut v = vec![0xFF; 4];
    v.push(kind);
    v
}

fn cstr(v: &mut Vec<u8>, s: &str) {
    v.extend_from_slice(s.as_bytes());
    v.push(0);
}

fn info_fixture() -> Vec<u8> {
    let mut v = header(0x49);
    v.push(17);
    for s in ["Test Server", "map_one", "folder", "Test Game"] {
        cstr(&mut v, s);
    }
    v.extend_from_slice(&730u16.to_le_bytes());
    v.extend_from_slice(&[3, 16, 1, b'd', b'l', 0, 1]);
    cstr(&mut v, "1.2.3");
    v.push(0x80 | 0x20);
    v.extend_from_slice(&27015u16.to_le_bytes());
    cstr(&mut v, "tag1,tag2");
    v
}

fn rules_fixture(count: usize) -> Vec<u8> {
    let mut v = header(0x45);
    v.extend_from_slice(&u16::try_from(count).unwrap().to_le_bytes());
    for i in 0..count {
        cstr(&mut v, &format!("rule{i}"));
        cstr(&mut v, &format!("value{i}"));
    }
    v
}

fn split(id: u32, payload: &[u8], chunk: usize) -> Vec<Vec<u8>> {
    let chunks: Vec<&[u8]> = payload.chunks(chunk).collect();
    chunks
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let mut v = vec![0xFE, 0xFF, 0xFF, 0xFF];
            v.extend_from_slice(&id.to_le_bytes());
            v.push(u8::try_from(chunks.len()).unwrap());
            v.push(u8::try_from(i).unwrap());
            v.extend_from_slice(&1248u16.to_le_bytes());
            v.extend_from_slice(c);
            v
        })
        .collect()
}

#[test]
fn parses_info() {
    let info = parse_info(&info_fixture()).unwrap();
    assert_eq!(info.name, "Test Server");
    assert_eq!(info.map, "map_one");
    assert_eq!(info.game, "Test Game");
    assert_eq!(info.app_id, 730);
    assert_eq!((info.players, info.max_players, info.bots), (3, 16, 1));
    assert_eq!(info.server_type, ServerType::Dedicated);
    assert_eq!(info.environment, Environment::Linux);
    assert!(!info.password);
    assert!(info.vac);
    assert_eq!(info.version, "1.2.3");
    assert_eq!(info.extra.port, Some(27015));
    assert_eq!(info.extra.keywords.as_deref(), Some("tag1,tag2"));
}

#[test]
fn parses_info_without_extra_data() {
    let mut data = info_fixture();
    data.truncate(data.len() - "tag1,tag2\0".len() - 3);
    assert!(parse_info(&data).unwrap().extra.port.is_none());
}

#[test]
fn truncated_packets_return_err() {
    let info = info_fixture();
    for len in 0..info.len() - 14 {
        assert!(parse_info(&info[..len]).is_err(), "len {len}");
    }
    let mut players = header(0x44);
    players.push(2);
    players.extend_from_slice(&[0, b'a', 0, 1, 0, 0, 0, 0, 0, 0, 0]);
    assert!(parse_players(&players).is_err());
    let rules = rules_fixture(3);
    assert!(parse_rules(&rules[..rules.len() - 3]).is_err());
    assert!(parse_info(&[]).is_err());
}

#[test]
fn wrong_kind_and_oversized_counts_are_rejected() {
    assert!(matches!(
        parse_players(&info_fixture()),
        Err(QueryError::Unexpected(0x49))
    ));
    let mut rules = header(0x45);
    rules.extend_from_slice(&u16::MAX.to_le_bytes());
    assert!(parse_rules(&rules).is_err());
}

#[test]
fn reassembles_out_of_order() {
    let payload = rules_fixture(40);
    let parts = split(7, &payload, 100);
    assert!(parts.len() > 3);
    let mut reassembler = Reassembler::new();
    let mut order: Vec<usize> = (0..parts.len()).collect();
    order.reverse();
    order.swap(0, 1);
    let mut done = None;
    for i in order {
        done = reassembler.push(&parts[i]).unwrap();
    }
    let rules = parse_rules(&done.unwrap()).unwrap();
    assert_eq!(rules.0.len(), 40);
    assert_eq!(rules.0[39], ("rule39".into(), "value39".into()));
}

#[test]
fn reassembly_rejects_bad_headers() {
    let part = |id: u32, total: u8, number: u8| {
        let mut v = vec![0xFE, 0xFF, 0xFF, 0xFF];
        v.extend_from_slice(&id.to_le_bytes());
        v.extend_from_slice(&[total, number, 0, 0, 1, 2, 3]);
        v
    };
    assert!(Reassembler::new().push(&part(1, 0, 0)).is_err());
    assert!(Reassembler::new().push(&part(1, 33, 0)).is_err());
    assert!(Reassembler::new().push(&part(1, 2, 2)).is_err());
    assert!(matches!(
        Reassembler::new().push(&part(0x8000_0001, 2, 0)),
        Err(QueryError::Unsupported(_))
    ));
    let mut r = Reassembler::new();
    assert!(r.push(&part(1, 2, 0)).unwrap().is_none());
    assert!(r.push(&part(2, 2, 1)).is_err());
    assert!(r.push(&part(1, 3, 1)).is_err());
    assert!(Reassembler::new().push(&[1, 2, 3, 4, 5]).is_err());
    assert!(Reassembler::new().push(&[0xFE, 0xFF]).is_err());
}

async fn responder() -> (SocketAddr, UdpSocket) {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    (socket.local_addr().unwrap(), socket)
}

#[tokio::test]
async fn info_without_challenge() {
    let (addr, socket) = responder().await;
    tokio::spawn(async move {
        let mut buf = [0u8; 256];
        let (n, peer) = socket.recv_from(&mut buf).await.unwrap();
        assert_eq!(&buf[..5], &[0xFF, 0xFF, 0xFF, 0xFF, b'T']);
        assert_eq!(n, 5 + "Source Engine Query\0".len());
        socket.send_to(&info_fixture(), peer).await.unwrap();
    });
    let info = A2sClient::new(addr).unwrap().info().await.unwrap();
    assert_eq!(info.name, "Test Server");
    assert!(info.latency > Duration::ZERO);
}

#[tokio::test]
async fn info_with_challenge() {
    let (addr, socket) = responder().await;
    tokio::spawn(async move {
        let mut buf = [0u8; 256];
        let (_, peer) = socket.recv_from(&mut buf).await.unwrap();
        let mut challenge = header(0x41);
        challenge.extend_from_slice(&[9, 8, 7, 6]);
        socket.send_to(&challenge, peer).await.unwrap();
        let (n, peer) = socket.recv_from(&mut buf).await.unwrap();
        assert_eq!(&buf[n - 4..n], &[9, 8, 7, 6]);
        socket.send_to(&info_fixture(), peer).await.unwrap();
    });
    let info = A2sClient::new(addr).unwrap().info().await.unwrap();
    assert_eq!(info.app_id, 730);
}

#[tokio::test]
async fn players_with_challenge() {
    let (addr, socket) = responder().await;
    tokio::spawn(async move {
        let mut buf = [0u8; 256];
        let (n, peer) = socket.recv_from(&mut buf).await.unwrap();
        assert_eq!(
            &buf[..n],
            &[0xFF, 0xFF, 0xFF, 0xFF, b'U', 0xFF, 0xFF, 0xFF, 0xFF]
        );
        let mut challenge = header(0x41);
        challenge.extend_from_slice(&[1, 2, 3, 4]);
        socket.send_to(&challenge, peer).await.unwrap();
        let (n, peer) = socket.recv_from(&mut buf).await.unwrap();
        assert_eq!(&buf[5..n], &[1, 2, 3, 4]);
        let mut players = header(0x44);
        players.push(1);
        players.push(0);
        cstr(&mut players, "alice");
        players.extend_from_slice(&5i32.to_le_bytes());
        players.extend_from_slice(&12.5f32.to_le_bytes());
        socket.send_to(&players, peer).await.unwrap();
    });
    let players = A2sClient::new(addr).unwrap().players().await.unwrap();
    assert_eq!(players.len(), 1);
    assert_eq!(players[0].name, "alice");
    assert_eq!(players[0].score, 5);
}

#[tokio::test]
async fn multi_packet_rules_out_of_order() {
    let (addr, socket) = responder().await;
    let payload = rules_fixture(60);
    tokio::spawn(async move {
        let mut buf = [0u8; 256];
        let (_, peer) = socket.recv_from(&mut buf).await.unwrap();
        let mut challenge = header(0x41);
        challenge.extend_from_slice(&[4, 3, 2, 1]);
        socket.send_to(&challenge, peer).await.unwrap();
        let (_, peer) = socket.recv_from(&mut buf).await.unwrap();
        let mut parts = split(0x1234, &payload, 200);
        parts.reverse();
        for p in parts {
            socket.send_to(&p, peer).await.unwrap();
        }
    });
    let rules = A2sClient::new(addr).unwrap().rules().await.unwrap();
    assert_eq!(rules.0.len(), 60);
}

#[tokio::test]
async fn silent_server_times_out_after_retries() {
    let (addr, socket) = responder().await;
    let counter = tokio::spawn(async move {
        let mut buf = [0u8; 256];
        let mut seen = 0;
        while tokio::time::timeout(Duration::from_millis(400), socket.recv_from(&mut buf))
            .await
            .is_ok()
        {
            seen += 1;
        }
        seen
    });
    let client = A2sClient::new(addr)
        .unwrap()
        .with_timeout(Duration::from_millis(50));
    assert!(matches!(client.info().await, Err(QueryError::Timeout)));
    assert_eq!(counter.await.unwrap(), 3);
}

#[tokio::test]
async fn endless_challenges_are_cut_off() {
    let (addr, socket) = responder().await;
    tokio::spawn(async move {
        let mut buf = [0u8; 256];
        loop {
            let Ok((_, peer)) = socket.recv_from(&mut buf).await else {
                return;
            };
            let mut challenge = header(0x41);
            challenge.extend_from_slice(&[1, 1, 1, 1]);
            let _ = socket.send_to(&challenge, peer).await;
        }
    });
    assert!(A2sClient::new(addr).unwrap().info().await.is_err());
}

#[test]
fn rejects_non_loopback_targets() {
    let addr: SocketAddr = "192.0.2.1:27015".parse().unwrap();
    assert!(matches!(
        A2sClient::new(addr),
        Err(QueryError::NotLoopback(_))
    ));
}
