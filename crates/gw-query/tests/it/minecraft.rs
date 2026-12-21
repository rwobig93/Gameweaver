//! Server List Ping parsing against fixtures and the client against a local TCP responder.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use gw_query::QueryError;
use gw_query::minecraft::{
    MAX_PACKET, MinecraftClient, decode_varint, encode_varint, parse_status_json,
    parse_status_packet,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const JSON: &str = r#"{"version":{"name":"1.21.4","protocol":769},"players":{"max":20,"online":2,"sample":[{"name":"alice","id":"x"}]},"description":{"text":"Hello ","extra":[{"text":"§aworld","color":"green"}]}}"#;

fn status_packet(json: &str) -> Vec<u8> {
    let mut body = encode_varint(0);
    body.extend(encode_varint(i32::try_from(json.len()).unwrap()));
    body.extend_from_slice(json.as_bytes());
    body
}

#[test]
fn parses_fixture() {
    let status = parse_status_packet(&status_packet(JSON)).unwrap();
    assert_eq!(status.version, "1.21.4");
    assert_eq!(status.protocol, 769);
    assert_eq!((status.players_online, status.players_max), (2, 20));
    assert_eq!(status.sample, ["alice"]);
    assert_eq!(status.description, "Hello world");
}

#[test]
fn plain_string_description() {
    let status =
        parse_status_json(br#"{"description":"A Server","players":{"online":0,"max":5}}"#).unwrap();
    assert_eq!(status.description, "A Server");
}

#[test]
fn varint_round_trip_and_limits() {
    for v in [0, 1, 127, 128, 255, 25565, i32::MAX, -1, i32::MIN] {
        let enc = encode_varint(v);
        assert_eq!(decode_varint(&enc).unwrap(), (v, enc.len()));
    }
    assert!(matches!(
        decode_varint(&[0xFF; 6]),
        Err(QueryError::Invalid(_))
    ));
    assert!(decode_varint(&[0xFF, 0xFF, 0xFF, 0xFF, 0x7F]).is_err());
    assert!(decode_varint(&[0x80, 0x80]).is_err());
    assert!(decode_varint(&[]).is_err());
}

#[test]
fn rejects_malformed_status() {
    let packet = status_packet(JSON);
    assert!(parse_status_packet(&packet[..packet.len() - 5]).is_err());
    assert!(parse_status_packet(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]).is_err());
    assert!(parse_status_packet(&[0x01, 0x00]).is_err());
    assert!(parse_status_packet(&[0x00, 0x02, b'{', b'}']).is_ok());
    assert!(parse_status_json(b"not json").is_err());
}

async fn serve(response: Vec<u8>) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 64];
        let _ = stream.read(&mut buf).await;
        let _ = stream.write_all(&response).await;
        let _ = stream.shutdown().await;
    });
    addr
}

fn framed(body: &[u8]) -> Vec<u8> {
    let mut out = encode_varint(i32::try_from(body.len()).unwrap());
    out.extend_from_slice(body);
    out
}

#[tokio::test]
async fn client_reads_status() {
    let addr = serve(framed(&status_packet(JSON))).await;
    let status = MinecraftClient::new(addr).unwrap().status().await.unwrap();
    assert_eq!(status.players_online, 2);
    assert!(status.latency > std::time::Duration::ZERO);
}

#[tokio::test]
async fn client_rejects_oversized_length() {
    let addr = serve(encode_varint(i32::try_from(MAX_PACKET + 1).unwrap())).await;
    assert!(matches!(
        MinecraftClient::new(addr).unwrap().status().await,
        Err(QueryError::TooLarge)
    ));
    let addr = serve(vec![0xFF; 6]).await;
    assert!(matches!(
        MinecraftClient::new(addr).unwrap().status().await,
        Err(QueryError::Invalid(_))
    ));
}

#[tokio::test]
async fn client_errors_on_truncated_response() {
    let mut data = framed(&status_packet(JSON));
    data.truncate(data.len() - 10);
    let addr = serve(data).await;
    assert!(MinecraftClient::new(addr).unwrap().status().await.is_err());
}
