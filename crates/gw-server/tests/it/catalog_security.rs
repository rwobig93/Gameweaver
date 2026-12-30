//! Negative tests of the catalog's untrusted-input surfaces: the SSRF guard behind version
//! checks, the upstream catalog and Steam, hostile bundles and imports, upload handling,
//! authorization sweeps, Woven downloads, CSRF on catalog writes and secret leakage.
//!
//! Definition, overlay and placeholder attacks live in
//! `crates/gw-gamedef/tests/hostile_definitions.rs`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value,
    clippy::similar_names,
    clippy::expect_fun_call,
    clippy::manual_assert,
    clippy::ignored_unit_patterns
)]

use crate::{auth_support, authz, harness, woven_support};

use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use auth_support::Call;
use authz::{Who, World};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use gw_common::net::{
    GuardedResolver, HostAllowlist, Lookup, LookupFuture, NetClientBuilder, SharedAllowlist,
};
use gw_db::repo::commands::{CommandRepo, CommandRow, SqlCommandRepo};
use gw_protocol::command::CommandKind;
use gw_server::catalog::collection::Catalog;
use gw_server::catalog::export::RawBundle;
use gw_server::catalog::games::ImagePolicy;
use gw_server::catalog::legacy_import::LegacyConverter;
use gw_server::catalog::manual::version_check::{CheckSetup, Fetcher, Follow, VersionCheckConfig};
use gw_server::catalog::portable::{PortableDoc, csv_cell};
use gw_server::catalog::upstream_job::{UpstreamError, UpstreamSync, check_url};
use gw_server::woven::downloads;
use gw_server::woven::hosts::WovenPeer;
use harness::with_each_backend;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;
use woven_support::rig;

const GAMES: &str = "/api/v1/games";
const SETTINGS: &str = "/api/v1/settings";
const BOUNDARY: &str = "gw-sec-boundary";
const MIB: usize = 1024 * 1024;
/// A value that must never appear in any response, error or stored text.
const MARKER: &str = "marker-7c1f9e2a";

// ---------------------------------------------------------------------------------------
// Helpers

async fn send(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut call = Call::new(method, path).ip(91);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

async fn new_game(world: &World, name: &str) -> String {
    let (status, game) = send(
        world,
        Who::Admin,
        Method::POST,
        GAMES,
        Some(json!({ "name": name, "source_kind": "manual", "supports_linux": true })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{game}");
    game["id"].as_str().unwrap().to_owned()
}

async fn set_setting(world: &World, key: &str, value: Value) {
    let (status, body) = send(
        world,
        Who::Admin,
        Method::PATCH,
        SETTINGS,
        Some(json!({ key: value })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

fn multipart(fields: &[(&str, &str)], file: Option<(&str, &[u8])>) -> Vec<u8> {
    let mut body = Vec::new();
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    if let Some((filename, bytes)) = file {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    body
}

async fn upload_raw(
    world: &World,
    game: &str,
    body: Vec<u8>,
    content_type: &str,
) -> (StatusCode, Value) {
    let mut call = Call::post(&format!("{GAMES}/{game}/files")).ip(92);
    if let Some(cookie) = world.session_for(Who::Admin).await {
        call = call.cookie(&cookie);
    }
    let (mut parts, _) = call.build().into_parts();
    parts
        .headers
        .insert(header::CONTENT_TYPE, content_type.parse().unwrap());
    let reply = world
        .app
        .send(Request::from_parts(parts, Body::from(body)))
        .await;
    (reply.status, reply.body)
}

async fn upload(
    world: &World,
    game: &str,
    version: &str,
    filename: &str,
    bytes: &[u8],
    current: bool,
) -> (StatusCode, Value) {
    let fields = [
        ("version", version),
        ("make_current", if current { "true" } else { "false" }),
    ];
    upload_raw(
        world,
        game,
        multipart(&fields, Some((filename, bytes))),
        &format!("multipart/form-data; boundary={BOUNDARY}"),
    )
    .await
}

/// A name service answering from a script: each lookup takes the next answer, the last one
/// repeats.
struct Scripted {
    answers: Mutex<VecDeque<Vec<IpAddr>>>,
    lookups: Mutex<Vec<String>>,
}

impl Scripted {
    fn new(answers: &[&[IpAddr]]) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.iter().map(|a| a.to_vec()).collect()),
            lookups: Mutex::new(Vec::new()),
        })
    }

    fn lookups(&self) -> usize {
        self.lookups.lock().unwrap().len()
    }
}

impl Lookup for Scripted {
    fn lookup(&self, host: &str) -> LookupFuture {
        self.lookups.lock().unwrap().push(host.to_owned());
        let mut answers = self.answers.lock().unwrap();
        let next = if answers.len() > 1 {
            answers.pop_front()
        } else {
            answers.front().cloned()
        }
        .unwrap_or_default();
        Box::pin(async move { Ok(next) })
    }
}

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap()
}

struct Reply {
    status: u16,
    location: Option<String>,
    body: Vec<u8>,
}

fn redirect_to(to: &str) -> Reply {
    Reply {
        status: 302,
        location: Some(to.to_owned()),
        body: Vec::new(),
    }
}

fn ok_reply(body: impl Into<Vec<u8>>) -> Reply {
    Reply {
        status: 200,
        location: None,
        body: body.into(),
    }
}

/// A loopback HTTP server answering `GET path` from `routes(port, path)`; returns the port and a
/// counter of the paths requested.
async fn serve(
    routes: impl Fn(u16, &str) -> Reply + Send + Sync + 'static,
) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let routes = Arc::new(routes);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let (routes, log) = (Arc::clone(&routes), Arc::clone(&log));
            tokio::spawn(async move {
                let mut buf = vec![0_u8; 8192];
                let mut read = 0;
                while !buf[..read].windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf[read..]).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => read += n,
                    }
                }
                let head = String::from_utf8_lossy(&buf[..read]).to_string();
                let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
                log.lock().unwrap().push(path.clone());
                let answer = routes(port, &path);
                let mut out = format!(
                    "HTTP/1.1 {} X\r\nContent-Length: {}\r\nConnection: close\r\n",
                    answer.status,
                    answer.body.len()
                );
                if let Some(location) = &answer.location {
                    out.push_str("Location: ");
                    out.push_str(location);
                    out.push_str("\r\n");
                }
                out.push_str("\r\n");
                let _ = stream.write_all(out.as_bytes()).await;
                let _ = stream.write_all(&answer.body).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    (port, seen)
}

fn setup(url: &str, hosts: &[&str]) -> CheckSetup {
    CheckSetup {
        enabled: true,
        auto_fetch: false,
        allowed_download_hosts: hosts.iter().map(|h| (*h).to_owned()).collect(),
        config: VersionCheckConfig {
            url: url.to_owned(),
            version_selector: ".".to_owned(),
            version_pattern: None,
            os_names: None,
            download_url_selector: None,
            hash_selector: None,
            hash_algo: gw_server::catalog::manual::files::HashAlgo::Sha256,
            follow: None,
            values: BTreeMap::new(),
            version_template: None,
            download_url_template: None,
            file_name_template: None,
            hash_file: None,
        },
    }
}

fn fetcher(allow: &[&str], lookup: Option<Arc<dyn Lookup>>) -> Fetcher {
    let (list, _) = HostAllowlist::parse(allow);
    let shared = SharedAllowlist::new(list);
    let mut builder = NetClientBuilder::new(shared.clone()).timeout(Duration::from_secs(5));
    if let Some(lookup) = lookup {
        builder = builder.lookup(lookup);
    }
    Fetcher::with_builder(builder, shared)
}

// ---------------------------------------------------------------------------------------
// SSRF: version checks

#[tokio::test(flavor = "multi_thread")]
async fn version_check_urls_to_internal_literals_are_refused_over_the_api() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let game = new_game(&world, "Literals").await;
        let hosts = [
            "127.0.0.1",
            "10.0.0.1",
            "169.254.169.254",
            "0.0.0.0",
            "100.64.0.1",
            "192.168.1.1",
            "172.16.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "192.0.2.1",
        ];
        for host in hosts {
            for scheme in ["https", "http"] {
                let body = json!({
                    "enabled": true,
                    "allowed_download_hosts": [host],
                    "config": {
                        "url": format!("{scheme}://{host}/v?token={MARKER}"),
                        "version_selector": ".",
                    },
                });
                let (status, report) = send(
                    &world,
                    Who::Admin,
                    Method::POST,
                    &format!("{GAMES}/{game}/version-check/test"),
                    Some(body),
                )
                .await;
                assert!(
                    !report.to_string().contains(MARKER),
                    "{scheme}://{host} echoed the query: {report}"
                );
                if status == StatusCode::OK {
                    assert_eq!(
                        report["version"],
                        Value::Null,
                        "{scheme}://{host}: {report}"
                    );
                    assert!(
                        !report["errors"].as_array().unwrap().is_empty(),
                        "{scheme}://{host}: {report}"
                    );
                } else {
                    assert_eq!(
                        status,
                        StatusCode::BAD_REQUEST,
                        "{scheme}://{host}: {report}"
                    );
                }
            }
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn version_check_url_spellings_of_loopback_are_refused() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let game = new_game(&world, "Spellings").await;
        for url in [
            "https://2130706433/v",
            "https://0x7f.0.0.1/v",
            "https://0177.0.0.1/v",
            "https://127.1/v",
            "https://017700000001/v",
            "https://[::1]/v",
            "https://[::ffff:127.0.0.1]/v",
            "https://[::ffff:7f00:1]/v",
            "https://[fc00::1]/v",
            "https://[::]/v",
            "https://[64:ff9b::7f00:1]/v",
            "https://127.0.0.1.:443/v",
            "https://user:pw@127.0.0.1/v",
            "file:///etc/passwd",
            "ftp://127.0.0.1/v",
            "gopher://127.0.0.1:70/_x",
        ] {
            let body = json!({
                "enabled": true,
                "allowed_download_hosts": ["127.0.0.1"],
                "config": { "url": url, "version_selector": "." },
            });
            let (status, report) = send(
                &world,
                Who::Admin,
                Method::POST,
                &format!("{GAMES}/{game}/version-check/test"),
                Some(body),
            )
            .await;
            match status {
                StatusCode::OK => {
                    assert_eq!(report["version"], Value::Null, "{url}: {report}");
                    assert!(!report["errors"].as_array().unwrap().is_empty(), "{url}");
                }
                StatusCode::BAD_REQUEST => {}
                other => panic!("{url}: unexpected {other}: {report}"),
            }
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn version_check_names_resolving_to_internal_addresses_are_refused() {
    let answers = [
        "10.0.0.5",
        "127.0.0.1",
        "169.254.169.254",
        "100.64.0.1",
        "0.0.0.0",
        "192.168.0.10",
        "::1",
        "::",
        "::ffff:127.0.0.1",
        "::ffff:169.254.169.254",
        "fc00::1",
        "fe80::1",
        "64:ff9b::7f00:1",
        "2002:7f00:1::1",
    ];
    for answer in answers {
        for scheme in ["https", "http"] {
            let lookup = Scripted::new(&[&[ip(answer)]]);
            let fetcher = fetcher(&[], Some(lookup.clone()));
            let url = format!("{scheme}://files.example.test/v?token={MARKER}");
            let report = fetcher
                .evaluate(&setup(&url, &["files.example.test"]))
                .await;
            assert!(report.version.is_none(), "{scheme} {answer}: {report:?}");
            assert_eq!(report.errors.len(), 1, "{scheme} {answer}: {report:?}");
            let error = &report.errors[0];
            assert!(error.starts_with("request:"), "{scheme} {answer}: {error}");
            assert!(!error.contains(MARKER), "{scheme} {answer}: {error}");
            assert!(
                !error.contains("not an allowed host"),
                "{scheme} {answer} was refused by the host list, not the address guard: {error}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn listed_private_names_still_cannot_reach_forbidden_ranges() {
    // The admin allowlist opens private ranges for a named host, never link-local or metadata.
    for answer in ["169.254.169.254", "0.0.0.0", "::", "fe80::1", "224.0.0.1"] {
        let lookup = Scripted::new(&[&[ip(answer)]]);
        let fetcher = fetcher(&["files.example.test"], Some(lookup));
        let report = fetcher
            .evaluate(&setup(
                "http://files.example.test/v",
                &["files.example.test"],
            ))
            .await;
        assert!(
            report.version.is_none() && !report.errors.is_empty(),
            "{answer}: {report:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn dns_rebinding_gets_no_second_chance() {
    // Each connection resolves once, through the guard: a public answer followed by a private
    // one cannot be combined, and a mixed answer keeps only the public address.
    let allow = SharedAllowlist::default();
    let lookup = Scripted::new(&[&[ip("93.184.216.34")], &[ip("127.0.0.1")]]);
    let resolver = GuardedResolver::new(allow.clone(), lookup.clone());
    let first = resolver.vetted("rebind.example.test").await.unwrap();
    assert_eq!(first, [ip("93.184.216.34")]);
    assert!(resolver.vetted("rebind.example.test").await.is_err());
    assert_eq!(lookup.lookups(), 2);

    let mixed = Scripted::new(&[&[ip("127.0.0.1"), ip("93.184.216.34"), ip("169.254.169.254")]]);
    let resolver = GuardedResolver::new(allow, mixed);
    assert_eq!(
        resolver.vetted("mixed.example.test").await.unwrap(),
        [ip("93.184.216.34")]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_private_answer_costs_exactly_one_lookup_per_request() {
    let lookup = Scripted::new(&[&[ip("10.1.2.3")], &[ip("93.184.216.34")]]);
    let fetcher = fetcher(&[], Some(lookup.clone()));
    let report = fetcher
        .evaluate(&setup(
            "https://files.example.test/v",
            &["files.example.test"],
        ))
        .await;
    assert!(report.version.is_none(), "{report:?}");
    assert_eq!(
        lookup.lookups(),
        1,
        "the refused request must not look the name up again"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn redirects_to_internal_targets_are_refused() {
    let targets = [
        "http://10.0.0.1/x",
        "http://169.254.169.254/latest/meta-data/",
        "http://[::1]/x",
        "http://[::ffff:169.254.169.254]/x",
        "http://0.0.0.0/x",
        "http://100.64.0.1/x",
        "https://192.168.0.1/x",
        "file:///etc/passwd",
        "gopher://127.0.0.1:70/_x",
        "ftp://127.0.0.1/x",
        "http://user:pw@127.0.0.1/x",
        "//169.254.169.254/x",
    ];
    for target in targets {
        let to = target.to_owned();
        let (port, seen) = serve(move |_, _| redirect_to(&to)).await;
        // The caller host list covers every target host, so only the address guard stops them.
        let hosts = [
            "127.0.0.1",
            "10.0.0.1",
            "169.254.169.254",
            "::1",
            "0.0.0.0",
            "100.64.0.1",
            "192.168.0.1",
            "::ffff:169.254.169.254",
        ];
        let report = fetcher(&["127.0.0.1"], None)
            .evaluate(&setup(&format!("http://127.0.0.1:{port}/start"), &hosts))
            .await;
        assert!(report.version.is_none(), "{target}: {report:?}");
        assert!(!report.errors.is_empty(), "{target}: {report:?}");
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "{target}: only the first hop is fetched"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_redirect_outside_the_allowed_hosts_is_never_requested() {
    let (other_port, other_seen) = serve(|_, _| ok_reply("1.0")).await;
    let to = format!("http://localhost:{other_port}/v");
    let (port, _) = serve(move |_, _| redirect_to(&to)).await;
    let report = fetcher(&["127.0.0.1", "localhost"], None)
        .evaluate(&setup(
            &format!("http://127.0.0.1:{port}/start"),
            &["127.0.0.1"],
        ))
        .await;
    assert!(report.version.is_none(), "{report:?}");
    assert!(
        report.errors[0].contains("not an allowed host"),
        "{report:?}"
    );
    assert!(other_seen.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn long_redirect_chains_are_cut_off() {
    let (port, seen) = serve(|port, path| {
        let n: u32 = path.trim_start_matches("/hop").parse().unwrap_or(0);
        redirect_to(&format!("http://127.0.0.1:{port}/hop{}", n + 1))
    })
    .await;
    let report = fetcher(&["127.0.0.1"], None)
        .evaluate(&setup(
            &format!("http://127.0.0.1:{port}/hop0"),
            &["127.0.0.1"],
        ))
        .await;
    assert!(report.version.is_none(), "{report:?}");
    assert!(
        seen.lock().unwrap().len() <= 5,
        "{:?}",
        seen.lock().unwrap()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_manifest_cannot_point_the_follow_request_at_an_internal_host() {
    let (port, _) = serve(|_, _| {
        ok_reply(
            json!({
                "latest": "1.0",
                "url": "http://169.254.169.254/latest/meta-data/",
                "alt": "https://evil.example.test/x",
            })
            .to_string(),
        )
    })
    .await;
    for selector in ["$.url", "$.alt"] {
        let mut check = setup(
            &format!("http://127.0.0.1:{port}/m"),
            &["127.0.0.1", "169.254.169.254"],
        );
        check.config.version_selector = "latest".into();
        check.config.follow = Some(Follow {
            url_selector: Some(selector.to_owned()),
            url_template: None,
        });
        let report = fetcher(&["127.0.0.1"], None).evaluate(&check).await;
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.starts_with("follow request:")),
            "{selector}: {report:?}"
        );
        assert!(report.download_url.is_none() && report.hash.is_none());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn oversized_check_responses_are_cut_off() {
    let (port, _) = serve(|_, _| ok_reply(vec![b'7'; 6 * MIB])).await;
    let report = fetcher(&["127.0.0.1"], None)
        .evaluate(&setup(
            &format!("http://127.0.0.1:{port}/big"),
            &["127.0.0.1"],
        ))
        .await;
    assert!(report.version.is_none(), "{report:?}");
    assert!(report.errors[0].contains("larger than"), "{report:?}");
}

#[test]
fn download_host_lists_reject_malformed_entries() {
    for entry in [
        "",
        " ",
        "*",
        "*.",
        "a/b",
        "a b",
        "a:80",
        "[::1]",
        "user@host",
        "ex ample.com",
        "-a.com",
        "a-.com",
        "a..com",
        "http://example.com",
        "exa$mple.com",
        "*.*.com",
    ] {
        let check = setup("https://example.com/v", &[entry]);
        assert!(
            check.validated().is_err(),
            "host entry {entry:?} was accepted"
        );
    }
}

#[test]
fn download_host_wildcards_over_public_suffixes_are_refused() {
    for entry in [
        "*.com",
        "*.org",
        "*.net",
        "*.io",
        "*.co.uk",
        "*.localhost",
        "*.local",
        "*.internal",
    ] {
        let check = setup("https://example.com/v", &[entry]);
        assert!(
            check.validated().is_err(),
            "host entry {entry:?} was accepted"
        );
    }
}

#[test]
fn version_check_setups_refuse_credentials_and_other_schemes() {
    for url in [
        "https://user:pw@example.com/v",
        "ftp://example.com/v",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "https:///v",
        "https://other.example.test/v",
    ] {
        assert!(
            setup(url, &["example.com"]).validated().is_err(),
            "{url} was accepted"
        );
    }
    let long = format!("https://example.com/{}", "a".repeat(2100));
    assert!(setup(&long, &["example.com"]).validated().is_err());
}

// ---------------------------------------------------------------------------------------
// SSRF: upstream catalog

#[tokio::test(flavor = "multi_thread")]
async fn the_upstream_refuses_internal_urls() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let sync = UpstreamSync::new(db.clone(), None, Arc::clone(&world.app.state.events));
        for base in [
            "https://127.0.0.1/gw",
            "https://169.254.169.254/latest",
            "https://10.0.0.1/gw",
            "https://[::1]/gw",
            "https://[::ffff:127.0.0.1]/gw",
            "https://0.0.0.0/gw",
            "http://127.0.0.1/gw",
            "http://169.254.169.254/gw",
            "file:///etc/passwd",
            "ftp://127.0.0.1/gw",
        ] {
            let result = sync
                .fetch_and_import(base, None, "1970-01-01T00:00:00.000Z")
                .await;
            assert!(
                matches!(
                    result,
                    Err(UpstreamError::Fetch(_) | UpstreamError::Config(_))
                ),
                "{base}: {result:?}"
            );
        }
        let lookup = Scripted::new(&[&[ip("10.9.9.9")]]);
        let allow = SharedAllowlist::default();
        let sync = UpstreamSync::with_builder(
            db,
            None,
            Arc::clone(&world.app.state.events),
            NetClientBuilder::new(allow.clone()).lookup(lookup),
            allow,
        );
        let result = sync
            .fetch_and_import(
                "https://catalog.example.test/gw",
                None,
                "1970-01-01T00:00:00.000Z",
            )
            .await;
        assert!(matches!(result, Err(UpstreamError::Fetch(_))), "{result:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_upstream_does_not_follow_redirects_to_another_host() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let (other_port, other_seen) = serve(|_, _| ok_reply("{}")).await;
        let to = format!("http://localhost:{other_port}/gw/changes");
        let (port, _) = serve(move |_, _| redirect_to(&to)).await;
        let (list, _) = HostAllowlist::parse(&["127.0.0.0/8", "localhost"]);
        let allow = SharedAllowlist::new(list);
        let sync = UpstreamSync::with_builder(
            db,
            None,
            Arc::clone(&world.app.state.events),
            NetClientBuilder::new(allow.clone()),
            allow,
        );
        let result = sync
            .fetch_and_import(
                &format!("http://127.0.0.1:{port}/gw"),
                None,
                "1970-01-01T00:00:00.000Z",
            )
            .await;
        assert!(matches!(result, Err(UpstreamError::Fetch(_))), "{result:?}");
        assert!(other_seen.lock().unwrap().is_empty());
    })
    .await;
}

#[test]
fn upstream_url_setting_accepts_only_plain_https() {
    for bad in [
        "http://example.com/gw",
        "https://user:pw@example.com/gw",
        "https://example.com/gw?token=x",
        "https://example.com/gw#frag",
        "file:///etc/passwd",
        "ftp://example.com/gw",
        "javascript:alert(1)",
        "https://",
        "example.com/gw",
        "//example.com/gw",
    ] {
        assert!(check_url(bad).is_err(), "{bad} was accepted");
    }
    assert!(check_url("").is_ok());
    assert!(check_url("https://example.com/gw").is_ok());
}

// ---------------------------------------------------------------------------------------
// Steam responses

#[tokio::test(flavor = "multi_thread")]
async fn steam_responses_are_size_capped_and_redirects_to_internal_hosts_refused() {
    use gw_server::catalog::steam::client::{SteamClient, SteamEndpoints};
    let (port, _) = serve(|_, path| {
        if path.starts_with("/api/appdetails") {
            ok_reply(vec![b'x'; 8 * MIB])
        } else if path.starts_with("/v1/info") {
            redirect_to("http://169.254.169.254/latest/meta-data/")
        } else {
            ok_reply("{}")
        }
    })
    .await;
    let base = format!("http://127.0.0.1:{port}");
    let client = SteamClient::for_loopback(
        SteamEndpoints {
            api: base.clone(),
            app_info: base.clone(),
            store: base,
        },
        Duration::from_secs(10),
    )
    .unwrap()
    .with_interval(Duration::ZERO);
    let error = client.store_details(10).await.unwrap_err().to_string();
    assert!(error.contains("larger than"), "{error}");
    let error = client.app_info(10).await.unwrap_err().to_string();
    assert!(error.contains("refused"), "{error}");
}

// ---------------------------------------------------------------------------------------
// Bundles and imports

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

#[test]
fn bundle_bombs_are_cut_off_at_the_cap() {
    let cap = 1024 * 1024;
    // 256 MiB of zeros compress to well under 1 MiB; the cap applies after decompression.
    let bomb = {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        let chunk = vec![b' '; MIB];
        for _ in 0..256 {
            encoder.write_all(&chunk).unwrap();
        }
        encoder.finish().unwrap()
    };
    assert!(
        bomb.len() < cap,
        "the fixture must be a real bomb: {}",
        bomb.len()
    );
    let started = std::time::Instant::now();
    let error = RawBundle::parse(&bomb, cap as u64).unwrap_err().to_string();
    assert!(error.contains("larger than"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(5));

    let plain = vec![b' '; cap + 1];
    assert!(RawBundle::parse(&plain, cap as u64).is_err());
    assert!(PortableDoc::parse(&bomb, cap as u64).is_err());
}

#[test]
fn bundle_documents_with_hostile_shapes_are_refused_not_crashed() {
    let cap = 16 * MIB as u64;
    let deep = format!(
        r#"{{"format":"gameweaver-catalog","schema_version":1,"games":[{}1{}]}}"#,
        "[".repeat(100_000),
        "]".repeat(100_000)
    );
    for doc in [
        deep.as_str(),
        "",
        "null",
        "[]",
        "{}",
        r#"{"format":"gameweaver-catalog","schema_version":2,"games":[]}"#,
        r#"{"format":"other","schema_version":1,"games":[]}"#,
        r#"{"format":"gameweaver-catalog","schema_version":1,"games":[],"extra":1}"#,
        r#"{"format":"gameweaver-catalog","schema_version":1,"games":"x"}"#,
        "\u{feff}{\"format\":\"gameweaver-catalog\"}",
        "\u{0}",
    ] {
        assert!(
            RawBundle::parse(doc.as_bytes(), cap).is_err(),
            "{:?}",
            &doc[..doc.len().min(60)]
        );
    }
    // A truncated gzip stream and gzip with trailing garbage are refused or readable, never a panic.
    let good = gzip(br#"{"format":"gameweaver-catalog","schema_version":1,"games":[]}"#);
    let _ = RawBundle::parse(&good[..good.len() / 2], cap);
    let mut tail = good.clone();
    tail.extend_from_slice(b"garbage");
    let _ = RawBundle::parse(&tail, cap);
    assert!(RawBundle::parse(&good, cap).is_ok());
}

fn hostile_game(slug: &str, patch: Value) -> Value {
    let mut game = json!({
        "slug": slug, "name": "Hostile", "source_kind": "manual",
        "steam_app_id": null, "steam_server_app_id": null,
        "metadata": {}, "default_profile": null,
    });
    for (key, value) in patch.as_object().unwrap() {
        game[key] = value.clone();
    }
    // Every other field is fine, so a rejection is about the hostile one.
    game["metadata"]["supports_linux"] = json!(true);
    game
}

fn launch_doc(step: &Value) -> Value {
    json!({ "schema_version": 1, "launch": [step] })
}

#[tokio::test(flavor = "multi_thread")]
async fn hostile_games_in_a_bundle_are_rejected_one_by_one() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let hostile = vec![
            hostile_game("../etc", json!({})),
            hostile_game("UPPER", json!({})),
            hostile_game("a b", json!({})),
            hostile_game("x", json!({ "name": "" })),
            hostile_game("x2", json!({ "name": "a\u{0}b" })),
            hostile_game("x3", json!({ "source_kind": "shell" })),
            hostile_game("steam-no-server", json!({ "source_kind": "steam" })),
            hostile_game("neg", json!({ "source_kind": "steam", "steam_server_app_id": -4 })),
            hostile_game("img1", json!({ "metadata": { "cover_image_url": "javascript:alert(1)" } })),
            hostile_game("img2", json!({ "metadata": { "cover_image_url": "http://cdn.example.test/a.png" } })),
            hostile_game("img3", json!({ "metadata": { "cover_image_url": format!("https://user:{MARKER}@shared.fastly.steamstatic.com/a.png") } })),
            hostile_game("img4", json!({ "metadata": { "header_image_url": "https://169.254.169.254/a.png" } })),
            hostile_game("img5", json!({ "metadata": { "header_image_url": "https://evil.example.test/a.png" } })),
            hostile_game("store1", json!({ "metadata": { "store_url": "javascript:alert(1)" } })),
            hostile_game("store2", json!({ "metadata": { "store_url": "data:text/html,<script>1</script>" } })),
            hostile_game("desc", json!({ "metadata": { "description": "x".repeat(100_000) } })),
            hostile_game("list", json!({ "metadata": { "genres": vec!["g"; 500] } })),
            hostile_game("unknown", json!({ "unknown_field": 1 })),
            hostile_game("p-traversal", json!({ "default_profile": launch_doc(&json!({ "key": "s", "executable": "../../bin/sh" })) })),
            hostile_game("p-abs", json!({ "default_profile": launch_doc(&json!({ "key": "s", "executable": "/bin/sh" })) })),
            hostile_game("p-unc", json!({ "default_profile": launch_doc(&json!({ "key": "s", "executable": "\\\\srv\\x\\y.exe" })) })),
            hostile_game("p-interp", json!({ "default_profile": launch_doc(&json!({ "key": "s", "executable": "x.py", "interpreter": "python" })) })),
            hostile_game("p-env", json!({ "default_profile": launch_doc(&json!({ "key": "s", "executable": "x", "env": { "LD_PRELOAD": "x.so" } })) })),
            hostile_game("p-jvm", json!({ "default_profile": launch_doc(&json!({ "key": "s", "executable": "x.jar", "interpreter": "java", "interpreter_args": ["-javaagent:evil.jar"] })) })),
            hostile_game("p-version", json!({ "default_profile": { "schema_version": 9 } })),
            hostile_game("p-shape", json!({ "default_profile": "not an object" })),
        ];
        let count = hostile.len();
        let bundle = json!({
            "format": "gameweaver-catalog", "schema_version": 1,
            "generated_at": "", "source_instance": "", "games": hostile,
        });
        let (status, report) = send(
            &world,
            Who::Admin,
            Method::POST,
            "/api/v1/catalog/import",
            Some(bundle),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{report}");
        assert_eq!(report["new"], json!([]), "{report}");
        assert_eq!(report["updated"], json!([]), "{report}");
        assert_eq!(report["rejected"].as_array().unwrap().len(), count, "{report}");
        for rejection in report["rejected"].as_array().unwrap() {
            assert!(
                !rejection["reasons"].as_array().unwrap().is_empty(),
                "{rejection}"
            );
        }
        assert!(
            !report.to_string().contains(MARKER),
            "a rejection echoed credentials: {report}"
        );
        let (_, list) = send(&world, Who::Admin, Method::GET, GAMES, None).await;
        assert_eq!(list["total"], 0, "nothing hostile may be stored: {list}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn imports_without_settings_manage_cannot_carry_extra_args_in_any_spot() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let definition = json!({
            "schema_version": 1,
            "launch": [{
                "key": "s", "executable": "bin/server",
                "extra_args": ["-evil"],
            }],
        });
        let bundle = json!({
            "format": "gameweaver-catalog", "schema_version": 1, "games": [
                hostile_game("with-extra", json!({ "default_profile": definition })),
            ],
        });
        // The operator holds game.manage only through a custom role in the real world; the
        // importer rule is the same: without settings.manage the arguments are removed.
        let importer = gw_server::catalog::export::Importer::from_settings(db.clone(), None, false);
        let raw = RawBundle::parse(bundle.to_string().as_bytes(), 16 * MIB as u64).unwrap();
        let report = importer.import(raw, false).await.unwrap();
        assert_eq!(report.new.len(), 1, "{report:?}");
        let (_, game) = send(&world, Who::Admin, Method::GET, GAMES, None).await;
        let id = game["items"][0]["id"].as_str().unwrap().to_owned();
        let (_, profiles) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("/api/v1/profiles?game_id={id}"),
            None,
        )
        .await;
        assert!(
            !profiles.to_string().contains("-evil"),
            "extra args were stored: {profiles}"
        );
    })
    .await;
}

// ---------------------------------------------------------------------------------------
// CSV and portable documents

#[test]
fn csv_cells_cannot_start_a_formula() {
    for payload in [
        "=1+1",
        "+1+1",
        "-1+1",
        "@SUM(A1)",
        "\t=1+1",
        "\r=1+1",
        "\0=1+1",
        "=cmd|' /C calc'!A0",
        "==1",
        "=\"=\"",
    ] {
        let cell = csv_cell(payload);
        let unquoted = cell.trim_start_matches('"');
        assert!(
            unquoted.starts_with('\''),
            "{payload:?} stays a formula: {cell:?}"
        );
    }
    // Quoting still protects the structure.
    assert_eq!(csv_cell("a,b"), "\"a,b\"");
    assert_eq!(csv_cell("a\"b"), "\"a\"\"b\"");
    assert_eq!(csv_cell("a\nb"), "\"a\nb\"");
    assert!(csv_cell("a\r\nb").starts_with('"'));
}

#[test]
fn csv_cells_with_leading_blanks_cannot_start_a_formula() {
    for payload in [" =1+1", "\n=1+1", " \t=1+1", "\u{a0}=1+1", "\u{feff}=1+1"] {
        let cell = csv_cell(payload);
        let body = cell.trim_start_matches('"');
        let first = body
            .trim_start_matches([' ', '\t', '\r', '\n', '\u{a0}', '\u{feff}'])
            .chars()
            .next();
        assert!(
            body.starts_with('\'') || first != Some('='),
            "{payload:?} stays a formula: {cell:?}"
        );
    }
}

fn legacy_doc(resources: Vec<Value>, extra: Value) -> Value {
    let mut doc = json!({
        "friendlyName": "Legacy Hostile",
        "steamGameId": 1, "steamToolId": 2,
        "defaultGameProfile": { "resources": resources },
    });
    for (key, value) in extra.as_object().unwrap() {
        doc[key] = value.clone();
    }
    doc
}

fn legacy_resource(
    name: &str,
    path: &str,
    kind: u32,
    content: u32,
    startup: bool,
    items: Vec<Value>,
) -> Value {
    json!({
        "name": name, "pathWindows": path, "pathLinux": path, "pathMac": "",
        "startup": startup, "startupPriority": 1, "type": kind, "contentType": content,
        "args": "", "loadExisting": true, "configuration": items,
    })
}

#[test]
fn a_hostile_original_export_converts_without_unsafe_paths_or_leaks() {
    let converter = LegacyConverter::new(ImagePolicy::new(vec![
        "shared.fastly.steamstatic.com".into(),
    ]));
    let item = |key: &str, value: &str| json!({ "duplicateKey": false, "ignore": false, "path": "", "category": "S", "key": key, "value": value, "friendlyName": "" });
    let doc = legacy_doc(
        vec![
            legacy_resource("Exec", "..\\..\\evil.exe", 6, 10, true, vec![]),
            legacy_resource("Abs", "C:\\Windows\\x.ini", 4, 1, false, vec![]),
            legacy_resource("Unc", "\\\\srv\\share\\x.ini", 4, 1, false, vec![]),
            legacy_resource("Ads", "a.ini:stream", 4, 1, false, vec![]),
            legacy_resource("Dev", "CON", 4, 1, false, vec![]),
            legacy_resource("Trail", "a.ini.", 4, 1, false, vec![]),
            legacy_resource("Script", "x.py", 5, 8, true, vec![]),
            legacy_resource(
                "Good",
                "Config/Game.ini",
                4,
                1,
                false,
                vec![
                    item("ServerPassword", &format!("literal-{MARKER}")),
                    item("Mystery", &format!("%%%{MARKER}%%%")),
                ],
            ),
        ],
        json!({
            "urlLogo": "http://169.254.169.254/logo.png",
            "urlBackground": format!("https://user:{MARKER}@evil.example.test/b.png"),
            "urlWebsite": "javascript:alert(1)",
            "manualVersionUrlCheck": format!("http://169.254.169.254/?t={MARKER}"),
            "manualVersionUrlDownload": format!("http://10.0.0.1/?t={MARKER}"),
        }),
    );
    let converted = converter.convert(doc).unwrap();
    let text = format!("{:?}", converted.notes);
    assert!(
        !text.contains(MARKER),
        "a note echoed a secret or URL: {text}"
    );
    let game = serde_json::to_string(&converted.game).unwrap();
    assert!(!game.contains("169.254"), "{game}");
    assert!(!game.contains("javascript"), "{game}");
    assert_eq!(converted.game.metadata.cover_image_url, "");
    assert_eq!(converted.game.metadata.header_image_url, "");
    let profile = converted
        .game
        .default_profile
        .expect(&format!("{:?}", converted.notes));
    let definition = gw_gamedef::Definition::from_json(&profile.to_string()).unwrap();
    gw_gamedef::validate_definition(&definition).unwrap();
    for resource in &definition.resources {
        for path in [&resource.path_windows, &resource.path_linux]
            .into_iter()
            .flatten()
        {
            gw_gamedef::validate_relative_path(path).unwrap();
        }
    }
    for step in &definition.launch {
        gw_gamedef::validate_relative_path(&step.executable).unwrap();
    }
    assert!(
        definition.resources.iter().all(|r| r.key == "good"),
        "only the safe resource may survive: {:?}",
        definition
            .resources
            .iter()
            .map(|r| &r.key)
            .collect::<Vec<_>>()
    );
}

// ---------------------------------------------------------------------------------------
// Uploads

#[tokio::test(flavor = "multi_thread")]
async fn upload_filenames_are_metadata_and_never_paths() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let game = new_game(&world, "Names").await;
        let names = [
            "../../../etc/passwd",
            "..\\..\\windows\\win.ini",
            "C:\\Windows\\x.zip",
            "con.zip",
            "a/b/c.tar.gz",
            "x.zip:stream",
            "..",
            ".",
            "  ",
        ];
        for (n, name) in names.iter().enumerate() {
            let (status, file) =
                upload(&world, &game, &format!("1.{n}"), name, b"payload", false).await;
            assert_eq!(status, StatusCode::CREATED, "{name:?}: {file}");
            let shown = file["filename"].as_str().unwrap();
            assert!(!shown.contains(['/', '\\']), "{name:?} -> {shown:?}");
            assert!(
                !shown.chars().any(char::is_control),
                "{name:?} -> {shown:?}"
            );
            assert_ne!(shown, "..");
            assert_ne!(shown, "");
        }
        // Everything under the data directory is either a stored file or the empty scratch dir.
        let root = world.app.dir.path().join("files");
        let mut stored = 0;
        for game_dir in std::fs::read_dir(&root).unwrap().flatten() {
            let name = game_dir.file_name().to_string_lossy().into_owned();
            if name == ".incoming" {
                assert_eq!(std::fs::read_dir(game_dir.path()).unwrap().count(), 0);
                continue;
            }
            assert_eq!(name, game, "unexpected directory below files/");
            for file in std::fs::read_dir(game_dir.path()).unwrap().flatten() {
                assert!(uuid::Uuid::parse_str(&file.file_name().to_string_lossy()).is_ok());
                stored += 1;
            }
        }
        assert_eq!(stored, names.len());
        // Nothing escaped the data directory.
        let outside = world.app.dir.path().parent().unwrap();
        for leaked in ["passwd", "win.ini", "x.zip"] {
            assert!(!outside.join(leaked).exists(), "{leaked} escaped");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn upload_filenames_lose_bidi_and_format_characters() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let game = new_game(&world, "Bidi").await;
        let (status, file) = upload(&world, &game, "1.0", "evil\u{202e}gnp.exe", b"x", false).await;
        assert_eq!(status, StatusCode::CREATED, "{file}");
        let shown = file["filename"].as_str().unwrap();
        assert!(
            !shown.chars().any(|c| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200b}'..='\u{200f}')),
            "{shown:?}"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn oversized_fields_and_wrong_content_types_are_refused_early() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let game = new_game(&world, "Fields").await;
        set_setting(&world, "files.max_upload_bytes", json!(MIB)).await;
        // A giant text field is refused without being buffered whole.
        let big = "x".repeat(8 * MIB);
        let body = multipart(
            &[("version", "1.0"), ("notes", big.as_str())],
            Some(("a.bin", b"x")),
        );
        let (status, reply) = upload_raw(
            &world,
            &game,
            body,
            &format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .await;
        assert!(
            matches!(
                status,
                StatusCode::PAYLOAD_TOO_LARGE
                    | StatusCode::BAD_REQUEST
                    | StatusCode::UNPROCESSABLE_ENTITY
            ),
            "{status}: {reply}"
        );
        for content_type in [
            "text/plain",
            "application/x-www-form-urlencoded",
            "application/json",
        ] {
            let (status, _) =
                upload_raw(&world, &game, b"version=1.0".to_vec(), content_type).await;
            assert!(
                matches!(
                    status,
                    StatusCode::FORBIDDEN
                        | StatusCode::BAD_REQUEST
                        | StatusCode::UNSUPPORTED_MEDIA_TYPE
                ),
                "{content_type}: {status}"
            );
        }
        let (_, files) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("{GAMES}/{game}/files"),
            None,
        )
        .await;
        assert_eq!(files, json!([]));
        let incoming = world.app.dir.path().join("files").join(".incoming");
        assert_eq!(std::fs::read_dir(incoming).map_or(0, Iterator::count), 0);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_set_current_calls_never_leave_two_current_files() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let world = Arc::new(world);
        let game = new_game(&world, "Race").await;
        let mut ids = Vec::new();
        for n in 0..6 {
            let (status, file) = upload(
                &world,
                &game,
                &format!("1.{n}"),
                "a.bin",
                format!("f{n}").as_bytes(),
                n == 0,
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{file}");
            ids.push(file["id"].as_str().unwrap().to_owned());
        }
        for round in 0..3 {
            let mut tasks = Vec::new();
            for n in 0..12 {
                let (world, game) = (Arc::clone(&world), game.clone());
                let id = ids[(n + round) % ids.len()].clone();
                tasks.push(tokio::spawn(async move {
                    send(
                        &world,
                        Who::Admin,
                        Method::PATCH,
                        &format!("{GAMES}/{game}/files/{id}"),
                        Some(json!({ "current": true })),
                    )
                    .await
                }));
            }
            for task in tasks {
                let (status, body) = task.await.unwrap();
                assert!(
                    matches!(status, StatusCode::OK | StatusCode::CONFLICT),
                    "{status}: {body}"
                );
            }
            let (_, list) = send(
                &world,
                Who::Admin,
                Method::GET,
                &format!("{GAMES}/{game}/files"),
                None,
            )
            .await;
            let current: Vec<&Value> = list
                .as_array()
                .unwrap()
                .iter()
                .filter(|f| f["is_current"] == true)
                .collect();
            assert_eq!(current.len(), 1, "round {round}: {list}");
            let (_, versions) = send(
                &world,
                Who::Admin,
                Method::GET,
                &format!("{GAMES}/{game}/versions"),
                None,
            )
            .await;
            let flagged = versions
                .as_array()
                .unwrap()
                .iter()
                .filter(|v| v["is_current"] == true)
                .count();
            assert!(flagged <= 1, "round {round}: {versions}");
        }
    })
    .await;
}

// ---------------------------------------------------------------------------------------
// Authorization and CSRF sweeps

const CATALOG_PREFIXES: [&str; 5] = [
    "/api/v1/games",
    "/api/v1/profiles",
    "/api/v1/steam",
    "/api/v1/catalog",
    "/api/v1/portable",
];
const UNKNOWN_ID: &str = "00000000-0000-7000-8000-00000000dead";

fn catalog_routes() -> Vec<gw_server::rbac::routes::RouteSpec> {
    let table = gw_server::api::router().table();
    let routes: Vec<_> = table
        .specs()
        .iter()
        .filter(|s| {
            CATALOG_PREFIXES
                .iter()
                .any(|p| s.path == *p || s.path.starts_with(&format!("{p}/")))
        })
        .cloned()
        .collect();
    assert!(
        routes.len() > 20,
        "the sweep must cover the catalog routes: {}",
        routes.len()
    );
    routes
}

fn concrete(path: &str) -> String {
    let mut out = String::new();
    let mut rest = path;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        out.push_str(UNKNOWN_ID);
        rest = &rest[rest[open..].find('}').map_or(rest.len(), |c| open + c + 1)..];
    }
    out.push_str(rest);
    out
}

fn is_write(method: &Method) -> bool {
    !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

#[test]
fn catalog_routes_have_the_expected_policies() {
    use gw_server::rbac::Policy;
    for spec in catalog_routes() {
        let public = spec.path.starts_with("/api/v1/catalog/")
            && matches!(
                spec.path.as_str(),
                "/api/v1/catalog/changes" | "/api/v1/catalog/export"
            );
        if spec.policy == Policy::Public {
            assert!(
                public && spec.method == Method::GET,
                "{} {} must not be public",
                spec.method,
                spec.path
            );
        }
        if is_write(&spec.method) {
            assert!(
                !matches!(
                    spec.policy,
                    Policy::Authenticated
                        | Policy::Enrollment
                        | Policy::SecondFactor
                        | Policy::Public
                ),
                "{} {} writes with only a sign-in",
                spec.method,
                spec.path
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn catalog_routes_refuse_callers_without_the_verb() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        for spec in catalog_routes() {
            let path = concrete(&spec.path);
            let public_read = matches!(
                spec.path.as_str(),
                "/api/v1/catalog/changes" | "/api/v1/catalog/export"
            );
            let body = is_write(&spec.method).then(|| json!({}));

            // Anonymous callers get 401, except for the opt-in public export (off by default).
            let (status, reply) = send(
                &world,
                Who::Anonymous,
                spec.method.clone(),
                &path,
                body.clone(),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "anonymous {} {}: {reply}",
                spec.method,
                spec.path
            );
            let _ = public_read;

            let read_only_post = spec.policy
                == gw_server::rbac::Policy::Global(gw_server::rbac::catalog::Verb::GameView);
            if !is_write(&spec.method) || read_only_post {
                continue;
            }
            // Writes: nobody but an admin-grade principal gets past the guard.
            let manage_only = spec.policy
                == gw_server::rbac::Policy::Global(gw_server::rbac::catalog::Verb::GameManage);
            let denied: &[Who] = if manage_only {
                &[
                    Who::Unrelated,
                    Who::Owner,
                    Who::Operator,
                    Who::ServiceAccount,
                ]
            } else {
                &[Who::Unrelated, Who::Owner, Who::ServiceAccount]
            };
            for &who in denied {
                let (status, reply) =
                    send(&world, who, spec.method.clone(), &path, body.clone()).await;
                assert!(
                    matches!(
                        status,
                        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::UNAUTHORIZED
                    ),
                    "{who:?} {} {} answered {status}: {reply}",
                    spec.method,
                    spec.path
                );
            }
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn catalog_writes_refuse_cross_site_form_posts() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        for spec in catalog_routes().into_iter().filter(|s| is_write(&s.method)) {
            let path = concrete(&spec.path);
            let cookie = world.session_for(Who::Admin).await.unwrap();
            for (csrf, content_type, extra) in [
                (false, Some("application/json"), None),
                (false, Some("application/x-www-form-urlencoded"), None),
                (false, Some("text/plain"), None),
                (false, Some("multipart/form-data; boundary=x"), None),
                (true, Some("application/x-www-form-urlencoded"), None),
                (true, Some("text/plain"), None),
                (
                    true,
                    Some("application/json"),
                    Some(("sec-fetch-site", "cross-site")),
                ),
                (
                    true,
                    Some("application/json"),
                    Some(("origin", "https://evil.example.test")),
                ),
            ] {
                let mut call = Call::new(spec.method.clone(), &path).ip(93).cookie(&cookie);
                if !csrf {
                    call = call.without_csrf();
                }
                let (mut parts, _) = call.build().into_parts();
                if let Some(content_type) = content_type {
                    parts
                        .headers
                        .insert(header::CONTENT_TYPE, content_type.parse().unwrap());
                }
                if let Some((name, value)) = extra {
                    parts.headers.insert(name, value.parse().unwrap());
                }
                let reply = world
                    .app
                    .send(Request::from_parts(parts, Body::from("{}")))
                    .await;
                assert_eq!(
                    reply.status,
                    StatusCode::FORBIDDEN,
                    "{} {} csrf={csrf} {content_type:?} {extra:?}: {}",
                    spec.method,
                    spec.path,
                    reply.body
                );
            }
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_upload_route_takes_multipart() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let cookie = world.session_for(Who::Admin).await.unwrap();
        let body = multipart(&[("name", "x")], None);
        for path in [
            GAMES.to_owned(),
            "/api/v1/catalog/import".to_owned(),
            "/api/v1/portable/import".to_owned(),
        ] {
            let (mut parts, _) = Call::post(&path)
                .ip(94)
                .cookie(&cookie)
                .build()
                .into_parts();
            parts.headers.insert(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={BOUNDARY}")
                    .parse()
                    .unwrap(),
            );
            let reply = world
                .app
                .send(Request::from_parts(parts, Body::from(body.clone())))
                .await;
            assert_eq!(
                reply.status,
                StatusCode::FORBIDDEN,
                "{path}: {}",
                reply.body
            );
        }
    })
    .await;
}

// ---------------------------------------------------------------------------------------
// Profiles and previews

const GAME: &str = "00000000-0000-7000-8000-0000000000aa";

async fn seed_profiles(world: &World) {
    use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
    use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
    let old = "2020-01-01T00:00:00.000Z";
    let game = GameRow {
        id: GAME.to_owned(),
        name: "Profile Game".into(),
        slug: "profile-game".into(),
        description: String::new(),
        source_kind: "manual".into(),
        steam_app_id: None,
        steam_server_app_id: None,
        supports_windows: true,
        supports_linux: true,
        latest_version: String::new(),
        latest_version_checked_at: None,
        default_profile_id: None,
        cover_image_url: String::new(),
        header_image_url: String::new(),
        store_url: String::new(),
        created_at: old.into(),
        updated_at: old.into(),
        developers: "[]".into(),
        publishers: "[]".into(),
        genres: "[]".into(),
    };
    let db = world.db().clone();
    let games = SqlGameRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { games.create_in(tx, &game).await }))
        .await
        .unwrap();
    let default = json!({
        "schema_version": 1,
        "resources": [{ "key": "ini", "kind": "config_file", "content": "ini", "path_linux": "a.ini",
            "items": [{ "category": "S", "key": "Motd", "value": "hello" }] }],
    });
    let secret_overlay = json!({
        "schema_version": 1,
        "resources": [{ "key": "ini", "items": [{ "category": "S", "key": "Motd", "value": format!("private-{MARKER}") }] }],
    });
    for (id, kind, name, document) in [
        (gw_db::new_id(), "default", "Default", &default),
        (
            world.entities.profile_own.clone(),
            "shared",
            "Own",
            &secret_overlay,
        ),
        (
            world.entities.profile_other.clone(),
            "shared",
            "Other",
            &secret_overlay,
        ),
    ] {
        let row = ProfileRow {
            id,
            game_id: GAME.to_owned(),
            kind: kind.to_owned(),
            name: name.to_owned(),
            owner_id: None,
            allow_auto_delete: false,
            origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
            review_required: false,
            definition_json: document.to_string(),
            schema_version: 1,
            version: 1,
            created_at: old.into(),
            updated_at: old.into(),
        };
        let repo = SqlProfileRepo::new(db.clone());
        db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn profiles_without_a_grant_are_neither_readable_nor_guessable() {
    with_each_backend(|db, _| async move {
        let (mut world, _) = rig(db).await;
        world.add_user("nogrant", &[], &[gw_server::rbac::catalog::Verb::GameView]).await;
        seed_profiles(&world).await;
        let (own, other) = (
            world.entities.profile_own.clone(),
            world.entities.profile_other.clone(),
        );
        // The unrelated user holds no grant on either profile.
        for id in [&own, &other] {
            for (method, tail) in [
                (Method::GET, ""),
                (Method::GET, "/export"),
                (Method::POST, "/clone"),
                (Method::PATCH, ""),
                (Method::DELETE, ""),
            ] {
                let (status, reply) = send(
                    &world,
                    Who::Named("nogrant"),
                    method.clone(),
                    &format!("/api/v1/profiles/{id}{tail}"),
                    is_write(&method).then(|| json!({ "name": "x", "expected_version": 1 }).as_object().map(|o| if tail == "/clone" { json!({ "name": "x" }) } else { Value::Object(o.clone()) }).unwrap()),
                )
                .await;
                assert!(
                    matches!(status, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN | StatusCode::METHOD_NOT_ALLOWED),
                    "{method} {tail}: {status}: {reply}"
                );
                assert!(!reply.to_string().contains(MARKER), "{method} {tail}: {reply}");
            }
        }
        let (status, list) = send(&world, Who::Named("nogrant"), Method::GET, "/api/v1/profiles", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!list.to_string().contains(MARKER), "{list}");
        // A grantless caller with game.view cannot read a profile through the preview either.
        for id in [&own, &other] {
            let (status, reply) = send(
                &world,
                Who::Named("nogrant"),
                Method::POST,
                "/api/v1/profiles/preview",
                Some(json!({ "game_id": GAME, "shared_profile_id": id, "override": { "schema_version": 1 } })),
            )
            .await;
            assert!(!reply.to_string().contains(MARKER), "preview of {id}: {status} {reply}");
        }
        // Same for the portable export of a shared profile.
        let (_, reply) = send(
            &world,
            Who::Named("nogrant"),
            Method::GET,
            &format!("/api/v1/portable/profiles/{other}"),
            None,
        )
        .await;
        assert!(!reply.to_string().contains(MARKER), "{reply}");
    })
    .await;
}

// ---------------------------------------------------------------------------------------
// Woven downloads

fn peer(host: &str) -> WovenPeer {
    WovenPeer {
        host_id: host.to_owned(),
        serial: "01".into(),
    }
}

async fn download(world: &World, file: &str, peer: Option<WovenPeer>) -> StatusCode {
    let mut request = Request::builder()
        .method(Method::GET)
        .uri(format!("/woven/v1/files/{file}"))
        .body(Body::empty())
        .unwrap();
    if let Some(peer) = peer {
        request.extensions_mut().insert(peer);
    }
    downloads::routes()
        .with_state(world.app.state.clone())
        .oneshot(request)
        .await
        .unwrap()
        .status()
}

async fn start_install(world: &World, host: &str, game: &str, state: &str) {
    let kind = CommandKind::ServerInstall {
        server_id: uuid::Uuid::nil(),
        game_id: game.to_owned(),
        branch: None,
        manual: None,
    };
    let at = "2026-01-01T00:00:00.000Z".to_owned();
    let row = CommandRow {
        id: gw_db::new_id(),
        host_id: host.to_owned(),
        server_id: None,
        kind: "server_install".into(),
        mutating: true,
        payload_json: serde_json::to_string(&kind).unwrap(),
        actor_id: None,
        target_id: None,
        state: state.to_owned(),
        attempt: 1,
        max_attempts: 1,
        lease_until: None,
        expires_at: None,
        expect_version: None,
        phase: None,
        percent: None,
        message: None,
        error_code: None,
        result_json: None,
        completed_after_expiry: false,
        created_at: at.clone(),
        started_at: None,
        finished_at: None,
        updated_at: at,
    };
    let (repo, db) = (
        SqlCommandRepo::new(world.app.db.clone()),
        world.app.db.clone(),
    );
    db.tx(move |tx| Box::pin(async move { repo.insert_in(tx, &row).await }))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn woven_downloads_are_denied_to_unrelated_hosts_and_games() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let game_a = new_game(&world, "Download A").await;
        let game_b = new_game(&world, "Download B").await;
        let (status, file_a) = upload(&world, &game_a, "1.0", "a.bin", b"aaa", true).await;
        assert_eq!(status, StatusCode::CREATED, "{file_a}");
        let file_a = file_a["id"].as_str().unwrap().to_owned();
        let (own, other) = (
            world.entities.host_own.clone(),
            world.entities.host_other.clone(),
        );

        // No certificate, and a certified host without any install.
        assert_eq!(
            download(&world, &file_a, None).await,
            StatusCode::FORBIDDEN.min(StatusCode::UNAUTHORIZED)
        );
        assert_eq!(
            download(&world, &file_a, Some(peer(&own))).await,
            StatusCode::FORBIDDEN
        );
        // An install of another game, or on another host, does not open the file.
        start_install(&world, &own, &game_b, "running").await;
        assert_eq!(
            download(&world, &file_a, Some(peer(&own))).await,
            StatusCode::FORBIDDEN
        );
        start_install(&world, &other, &game_a, "running").await;
        assert_eq!(
            download(&world, &file_a, Some(peer(&own))).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            download(&world, &file_a, Some(peer(&other))).await,
            StatusCode::OK
        );
        // A host that is not in the database at all is refused too, and so is a made up one.
        assert_eq!(
            download(
                &world,
                &file_a,
                Some(peer("00000000-0000-7000-8000-0000000000ff"))
            )
            .await,
            StatusCode::FORBIDDEN
        );
        // A finished install no longer opens the file.
        let (finished_world, _) = (&world, ());
        start_install(finished_world, &own, &game_a, "succeeded").await;
        assert_eq!(
            download(&world, &file_a, Some(peer(&own))).await,
            StatusCode::FORBIDDEN
        );
        // Malformed ids never reach the file system.
        for bad in ["..", "..%2f..%2fetc%2fpasswd", "not-a-uuid", "%00"] {
            let status = download(&world, bad, Some(peer(&other))).await;
            assert!(
                matches!(status, StatusCode::NOT_FOUND | StatusCode::BAD_REQUEST),
                "{bad}: {status}"
            );
        }
    })
    .await;
}

// ---------------------------------------------------------------------------------------
// Built-in games

#[test]
fn builtin_games_use_https_and_exact_download_hosts() {
    let catalog = Catalog::built_in().unwrap();
    assert!(!catalog.list().is_empty());
    for game in catalog.list() {
        // Steam tells the version of its games and delivers the files itself.
        assert!(
            game.version_check().is_none() || game.entry().steam_server_app_id.is_none(),
            "{}",
            game.id()
        );
        if let Some(check) = game.version_check() {
            assert!(
                check.config.url.starts_with("https://"),
                "{}: {}",
                game.id(),
                check.config.url
            );
            for host in &check.allowed_download_hosts {
                assert!(
                    !host.starts_with('*'),
                    "{}: wildcard host {host}",
                    game.id()
                );
            }
            assert!(
                !check.auto_fetch
                    || check.config.hash_selector.is_some()
                    || check.config.hash_file.is_some(),
                "{}: an automatic download needs a hash",
                game.id()
            );
        }
        let definition = gw_gamedef::Definition::from_json(&game.definition().to_string()).unwrap();
        let validated = gw_gamedef::validate_definition(&definition).unwrap();
        assert!(
            !validated.requires_admin(),
            "{}: a built-in must not ship free-form arguments",
            game.id()
        );
        if let Some(eula) = game.eula() {
            let _ = eula;
            assert!(
                !game.definition().to_string().contains("eula=true"),
                "{}: the license must never be pre-accepted",
                game.id()
            );
        }
    }
}
