#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;

/// A one-route HTTP/1.1 server on loopback that answers every request with `reply` and
/// counts connections.
struct Stub {
    port: u16,
    connections: Arc<AtomicUsize>,
}

impl Stub {
    async fn start(reply: impl Fn(u16, &str) -> String + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let (count, reply) = (Arc::clone(&connections), Arc::new(reply));
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                count.fetch_add(1, Ordering::SeqCst);
                let reply = Arc::clone(&reply);
                tokio::spawn(async move {
                    let mut buf = vec![0_u8; 4096];
                    let mut read = 0;
                    while !buf[..read].windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut buf[read..]).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => read += n,
                        }
                    }
                    let head = String::from_utf8_lossy(&buf[..read]).to_string();
                    let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
                    let _ = stream.write_all(reply(port, &path).as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self { port, connections }
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

fn ok(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn redirect(location: &str) -> String {
    format!(
        "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

/// A name service answering from a script: each lookup takes the next answer.
struct Scripted(Mutex<VecDeque<Vec<IpAddr>>>);

impl Scripted {
    fn new(answers: &[&[IpAddr]]) -> Arc<Self> {
        Arc::new(Self(Mutex::new(
            answers.iter().map(|a| a.to_vec()).collect(),
        )))
    }
}

impl Lookup for Scripted {
    fn lookup(&self, _host: &str) -> LookupFuture {
        let next = self.0.lock().unwrap().pop_front().unwrap_or_default();
        Box::pin(async move { Ok(next) })
    }
}

fn allow(entries: &[&str]) -> SharedAllowlist {
    let (list, ignored) = HostAllowlist::parse(entries);
    assert!(ignored.is_empty(), "{ignored:?}");
    SharedAllowlist::new(list)
}

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const PUBLIC: IpAddr = IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8));

#[tokio::test]
async fn allowlisted_loopback_is_reachable_and_unlisted_is_refused_before_connecting() {
    let stub = Stub::start(|_, _| ok("hello")).await;
    let url = format!("http://127.0.0.1:{}/x", stub.port);

    let refused = NetClient::new(allow(&[])).unwrap().get(&url).unwrap_err();
    assert!(refused.is_blocked(), "{refused}");

    let client = NetClient::new(allow(&["127.0.0.1"])).unwrap();
    let reply = client.get(&url).unwrap().send(1024).await.unwrap();
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.body, b"hello");
    assert_eq!(stub.connections(), 1);

    let too_big = client.get(&url).unwrap().send(3).await.unwrap_err();
    assert!(matches!(too_big, NetError::TooLarge(3)), "{too_big}");
}

#[tokio::test]
async fn literal_addresses_are_refused_even_when_listed() {
    let client =
        NetClient::new(allow(&["127.0.0.1", "0.0.0.0", "169.254.169.254", "[::]"])).unwrap();
    for url in [
        "https://0.0.0.0/",
        "https://100.64.0.1/",
        "https://[::ffff:127.0.0.1]/",
        "https://[fc00::1]/",
        "https://[::]/",
        "https://169.254.169.254/latest/meta-data/",
        "http://[::ffff:169.254.169.254]/",
    ] {
        let error = client.get(url).unwrap_err();
        assert!(error.is_blocked(), "{url}: {error}");
    }
}

#[tokio::test]
async fn a_rebinding_answer_is_refused_at_connect() {
    let stub = Stub::start(|_, _| ok("inside")).await;
    // First answer public (what a pre-check would have seen), then loopback.
    let lookup = Scripted::new(&[&[PUBLIC], &[LOOPBACK]]);
    let shared = allow(&[]);
    let resolver = GuardedResolver::new(shared.clone(), lookup.clone());
    assert_eq!(resolver.vetted("rebind.test").await.unwrap(), vec![PUBLIC]);

    let client = NetClientBuilder::new(shared)
        .lookup(lookup)
        .build()
        .unwrap();
    let url = format!("https://rebind.test:{}/", stub.port);
    let error = client.get(&url).unwrap().send(1024).await.unwrap_err();
    assert!(error.is_blocked(), "{error}");
    assert_eq!(stub.connections(), 0);

    // A mixed answer keeps only the vetted addresses.
    let mixed = Scripted::new(&[&[LOOPBACK, PUBLIC]]);
    let resolver = GuardedResolver::new(allow(&[]), mixed);
    assert_eq!(resolver.vetted("mixed.test").await.unwrap(), vec![PUBLIC]);
}

#[tokio::test]
async fn redirects_are_rechecked_on_every_hop() {
    let stub = Stub::start(|port, path| match path {
        "/to-private" => redirect("http://10.0.0.1/"),
        "/to-metadata" => redirect("http://169.254.169.254/"),
        "/to-http" => redirect("http://outside.test/"),
        "/to-name" => redirect(&format!("https://inside.test:{port}/ok")),
        "/to-other-host" => redirect("https://other.example/"),
        "/loop" => redirect(&format!("http://127.0.0.1:{port}/loop")),
        "/to-ok" => redirect(&format!("http://127.0.0.1:{port}/ok")),
        _ => ok("done"),
    })
    .await;
    let base = format!("http://127.0.0.1:{}", stub.port);
    let lookup = Scripted::new(&[&[LOOPBACK]]);
    let client = NetClientBuilder::new(allow(&["127.0.0.1"]))
        .lookup(lookup)
        .build()
        .unwrap();
    for path in [
        "/to-private",
        "/to-metadata",
        "/to-http",
        "/to-name",
        "/loop",
    ] {
        let error = client
            .get(&format!("{base}{path}"))
            .unwrap()
            .send(1024)
            .await
            .unwrap_err();
        assert!(error.is_blocked(), "{path}: {error}");
    }
    let reply = client
        .get(&format!("{base}/to-ok"))
        .unwrap()
        .send(1024)
        .await
        .unwrap();
    assert_eq!(reply.body, b"done");

    let restricted = NetClientBuilder::new(allow(&["127.0.0.1"]))
        .caller_hosts(CallerHosts::new(&["127.0.0.1"]))
        .build()
        .unwrap();
    let error = restricted
        .get(&format!("{base}/to-other-host"))
        .unwrap()
        .send(1024)
        .await
        .unwrap_err();
    assert!(error.is_blocked(), "{error}");
    assert!(
        restricted
            .get("https://other.example/")
            .unwrap_err()
            .is_blocked()
    );
}

#[tokio::test]
async fn zero_redirects_returns_the_redirect_and_never_follows_it() {
    let target = Stub::start(|_, _| ok("target")).await;
    let target_port = target.port;
    let stub = Stub::start(move |_, _| {
        format!(
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{target_port}/x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
    })
    .await;
    let client = NetClientBuilder::new(allow(&["127.0.0.1"]))
        .max_redirects(0)
        .build()
        .unwrap();
    let reply = client
        .post(&format!("http://127.0.0.1:{}/", stub.port))
        .unwrap()
        .form(&[("client_secret", "s3cret")])
        .send(1024)
        .await
        .unwrap();
    assert_eq!(reply.status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(target.connections(), 0);
}

#[test]
fn forms_are_percent_encoded() {
    assert_eq!(
        encode_form(&[("a b", "c&d=e"), ("x", "ü/~")]),
        "a%20b=c%26d%3De&x=%C3%BC%2F~"
    );
}

#[tokio::test]
async fn https_only_refuses_plain_http_on_a_listed_host() {
    let stub = Stub::start(|_, _| ok("hello")).await;
    let url = format!("http://127.0.0.1:{}/x", stub.port);
    let client = NetClientBuilder::new(allow(&["127.0.0.1"]))
        .https_only(true)
        .build()
        .unwrap();
    let refused = client.get(&url).unwrap_err();
    assert!(refused.is_blocked(), "{refused}");
    assert_eq!(stub.connections(), 0);
    // Redirects go through the same check.
    let plain = Url::parse("http://127.0.0.1/x").unwrap();
    assert!(check_scheme(&plain, true).is_err());
    assert!(check_scheme(&plain, false).is_ok());
}
