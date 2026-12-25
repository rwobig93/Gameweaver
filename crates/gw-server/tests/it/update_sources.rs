//! Which address the update check believes: every way the default address can fail to answer
//! leads to the fallback, every refusal is final, and the fallback gets the same verification.
//! The answers come from scripted local servers that can also break off, hang and redirect.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{authz, harness, woven_support};

use std::io::Write;
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use authz::World;
use gw_common::net::{HostAllowlist, Lookup, LookupFuture, NetClientBuilder, SharedAllowlist};
use gw_protocol::inventory::InstallKind;
use gw_server::settings::{Settings, SettingsRegistry};
use gw_server::updates::check::{CheckRun, Checked, UpdateChecker, UpdateSourceKind};
use gw_server::woven::bundle::BundledWoven;
use gw_server::woven::update_source::{SourceTargets, reasons};
use gw_server::woven::update_target::{UpdateQuery, UpdateState, UpdateTargets};
use gw_update::verify::{MAX_MANIFEST_BYTES, MAX_SIGNATURE_BYTES};
use gw_update::{TrustState, Version};
use harness::with_each_backend;
use serde_json::json;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;

const RELEASE_1_3: &str = "manifests/release-1.3.0.json";
const RELEASE_1_4: &str = "manifests/release-1.4.0-next.json";

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../gw-update/tests/fixtures")
        .join(name);
    std::fs::read(path).unwrap()
}

/// What a server does with one request.
#[derive(Clone)]
enum Reply {
    /// 200 with this body.
    File(Vec<u8>),
    /// This status with a body of so many bytes.
    Status(u16, usize),
    /// A redirect.
    To(String),
    /// 200 announcing the whole body, then the connection ends half-way.
    CutOff(Vec<u8>),
    /// The connection ends without an answer.
    Close,
    /// No answer while the connection stays open.
    Hang,
}

fn file(name: &str) -> Reply {
    Reply::File(fixture(name))
}

/// The answers for a manifest and its signature, one per request; the last one stays.
#[derive(Clone)]
struct Script(Vec<Reply>, Vec<Reply>);

impl Script {
    fn of(name: &str) -> Self {
        Self(vec![file(name)], vec![file(&format!("{name}.minisig2"))])
    }

    fn manifest(reply: Reply) -> Self {
        Self(vec![reply], Self::of(RELEASE_1_3).1)
    }

    fn signature(reply: Reply) -> Self {
        Self(Self::of(RELEASE_1_3).0, vec![reply])
    }

    /// Files of two releases, then `manifest` for the second try.
    fn mismatch_then(manifest: Reply) -> Self {
        Self(vec![file(RELEASE_1_3), manifest], Self::of(RELEASE_1_4).1)
    }
}

struct Host {
    url: String,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Host {
    async fn serve(script: Script) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/m.json", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&asked);
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(answer(socket, script.clone(), Arc::clone(&log)));
            }
        });
        Self { url, asked }
    }

    fn hits(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

async fn answer(
    mut socket: impl AsyncRead + AsyncWrite + Unpin,
    script: Script,
    log: Arc<Mutex<Vec<String>>>,
) {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        match socket.read_u8().await {
            Ok(byte) => head.push(byte),
            Err(_) => return,
        }
    }
    let path = String::from_utf8_lossy(&head)
        .split(' ')
        .nth(1)
        .unwrap_or_default()
        .to_owned();
    let nth = {
        let mut log = log.lock().unwrap();
        log.push(path.clone());
        log.iter().filter(|p| **p == path).count() - 1
    };
    let replies = if path.ends_with(".minisig2") {
        script.1
    } else {
        script.0
    };
    let head = |status: u16, length: usize, more: &str| {
        format!(
            "HTTP/1.1 {status} X\r\nContent-Length: {length}\r\nConnection: close\r\n{more}\r\n"
        )
        .into_bytes()
    };
    let bytes = match replies[nth.min(replies.len() - 1)].clone() {
        Reply::File(body) => [head(200, body.len(), ""), body].concat(),
        Reply::Status(status, length) => [head(status, length, ""), vec![b'x'; length]].concat(),
        Reply::To(to) => head(302, 0, &format!("Location: {to}\r\n")),
        Reply::CutOff(body) => {
            [head(200, body.len(), ""), body[..body.len() / 2].to_vec()].concat()
        }
        Reply::Close => return,
        Reply::Hang => std::future::pending().await,
    };
    let _ = socket.write_all(&bytes).await;
    let _ = socket.shutdown().await;
}

/// An address where nothing listens. The socket stays bound, so no other server of the test
/// gets its port.
fn nobody() -> String {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let url = format!("http://{}/m.json", socket.local_addr().unwrap());
    std::mem::forget(socket);
    url
}

/// A server whose certificate no system root signed, as somebody in the middle would present.
async fn untrusted_tls() -> String {
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["localhost".to_owned()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            rustls::pki_types::PrivateKeyDer::try_from(key.serialize_der()).unwrap(),
        )
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}/m.json", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(tls) = acceptor.accept(socket).await {
                    answer(tls, Script::of(RELEASE_1_4), Arc::default()).await;
                }
            });
        }
    });
    url
}

/// Name service of the tests: `private.invalid` is on a private network, no other name exists.
struct Names;

impl Lookup for Names {
    fn lookup(&self, host: &str) -> LookupFuture {
        let private = host == "private.invalid";
        Box::pin(async move {
            if private {
                Ok(vec![IpAddr::from([10, 0, 0, 9])])
            } else {
                Err(std::io::ErrorKind::NotFound.into())
            }
        })
    }
}

struct Checks {
    checker: UpdateChecker,
    trust: TrustState,
    dir: tempfile::TempDir,
}

impl Checks {
    fn new(default: &str, fallback: &str) -> Self {
        Self::with_settings(default, fallback, None)
    }

    fn with_settings(default: &str, fallback: &str, settings: Option<Arc<Settings>>) -> Self {
        let (list, _) = HostAllowlist::parse(&["127.0.0.0/8"]);
        let allow = SharedAllowlist::new(list);
        let dir = tempfile::tempdir().unwrap();
        let checker = UpdateChecker::with_builder(
            NetClientBuilder::new(allow.clone()).lookup(Arc::new(Names)),
            allow,
            settings,
            dir.path().join("update-check.json"),
        )
        .with_addresses(default, fallback)
        .with_default_timeout(Duration::from_secs(2));
        Self {
            checker,
            trust: TrustState::default(),
            dir,
        }
    }

    fn trusting(mut self, trust: &serde_json::Value) -> Self {
        self.trust = serde_json::from_value(trust.clone()).unwrap();
        self
    }

    async fn run(&self) -> CheckRun {
        self.run_at("1.2.0").await
    }

    async fn run_at(&self, installed: &str) -> CheckRun {
        self.checker.check(&v(installed), &self.trust).await
    }
}

fn offered(run: &CheckRun) -> Option<&str> {
    match &run.checked {
        Checked::Available { release, .. } => Some(&release.version),
        _ => None,
    }
}

fn kind(run: &CheckRun) -> Option<UpdateSourceKind> {
    run.source.as_ref().map(|source| source.kind)
}

/// The key that signed the 1.3.0 fixture.
fn signer() -> String {
    gw_update::signer_of(
        &fixture(RELEASE_1_3),
        &fixture(&format!("{RELEASE_1_3}.minisig2")),
        &std::collections::BTreeSet::new(),
    )
    .unwrap()
    .to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_address_that_gives_no_answer_leads_to_the_fallback() {
    let release = fixture(RELEASE_1_4);
    let mut cases = vec![
        ("nothing listens", nobody(), "the request"),
        (
            "unknown name",
            "https://gone.invalid/m.json".to_owned(),
            "the request failed",
        ),
        (
            "untrusted certificate",
            untrusted_tls().await,
            "the request failed",
        ),
    ];
    for (what, script, reason) in [
        (
            "closed without an answer",
            Script::manifest(Reply::Close),
            "the request failed",
        ),
        (
            "no answer in time",
            Script::manifest(Reply::Hang),
            "timed out",
        ),
        (
            "not published there yet",
            Script::manifest(Reply::Status(404, 9)),
            "answered 404",
        ),
        (
            "rate limited",
            Script::manifest(Reply::Status(429, 0)),
            "answered 429",
        ),
        (
            "server error",
            Script::manifest(Reply::Status(503, 0)),
            "answered 503",
        ),
        (
            "error page above the manifest limit",
            Script::manifest(Reply::Status(502, MAX_MANIFEST_BYTES + 1)),
            "answered 502",
        ),
        (
            "manifest cut off",
            Script::manifest(Reply::CutOff(release.clone())),
            "the request failed",
        ),
        (
            "manifest without its signature",
            Script::signature(Reply::Status(404, 9)),
            ".minisig2 answered 404",
        ),
        (
            "error page above the signature limit",
            Script::signature(Reply::Status(404, MAX_SIGNATURE_BYTES + 1)),
            ".minisig2 answered 404",
        ),
        (
            "signature cut off",
            Script::signature(Reply::CutOff(release.clone())),
            "the request failed",
        ),
        (
            "signature not in time",
            Script::signature(Reply::Hang),
            "timed out",
        ),
    ] {
        cases.push((what, Host::serve(script).await.url, reason));
    }
    for (what, url, reason) in cases {
        let fallback = Host::serve(Script::of(RELEASE_1_3)).await;
        let checks = Checks::new(&url, &fallback.url);
        let run = checks.run().await;
        assert_eq!(offered(&run), Some("1.3.0"), "{what}: {run:?}");
        assert_eq!(kind(&run), Some(UpdateSourceKind::Fallback), "{what}");
        assert_eq!(run.source.as_ref().unwrap().url, fallback.url, "{what}");
        let why = run.fallback_reason.clone().unwrap();
        assert!(why.contains(&url) && why.contains(reason), "{what}: {why}");
        // The cache pairs the fallback's own files, never one of each.
        let cache = checks.checker.cached();
        assert_eq!(cache.manifest.unwrap().into_bytes(), fixture(RELEASE_1_3));
        assert_eq!(
            (cache.source, cache.fallback_reason),
            (run.source, Some(why))
        );
    }
}

/// Every answer that is refused: what it is, the script, the trust state and the reason.
fn refusals() -> Vec<(&'static str, Script, serde_json::Value, &'static str)> {
    let mut tampered = fixture(RELEASE_1_3);
    let middle = tampered.len() / 2;
    tampered[middle] ^= 1;
    let elsewhere = |to: &str| Script::manifest(Reply::To(to.to_owned()));
    let mismatch = "does not match";
    let plain = |what, script, why| (what, script, json!({}), why);
    vec![
        plain(
            "tampered manifest",
            Script::manifest(Reply::File(tampered)),
            mismatch,
        ),
        plain(
            "mismatch, then closed",
            Script::mismatch_then(Reply::Close),
            mismatch,
        ),
        plain(
            "mismatch, then 404",
            Script::mismatch_then(Reply::Status(404, 0)),
            mismatch,
        ),
        plain(
            "mismatch, then silence",
            Script::mismatch_then(Reply::Hang),
            mismatch,
        ),
        plain(
            "mismatch, then cut off",
            Script::mismatch_then(Reply::CutOff(fixture(RELEASE_1_4))),
            mismatch,
        ),
        plain(
            "mismatch, then the signature is gone",
            Script(
                vec![file(RELEASE_1_3)],
                vec![
                    file(&format!("{RELEASE_1_4}.minisig2")),
                    Reply::Status(404, 0),
                ],
            ),
            mismatch,
        ),
        plain(
            "mismatch, then a forbidden redirect",
            Script::mismatch_then(Reply::To("http://10.0.0.9/m.json".into())),
            mismatch,
        ),
        plain(
            "unknown key",
            Script::of("manifests/release-1.3.0-foreign.json"),
            "does not trust",
        ),
        (
            "revoked key",
            Script::of(RELEASE_1_3),
            json!({ "revoked_key_ids": [signer()] }),
            "revoked key",
        ),
        plain(
            "a page instead of the signature",
            Script::signature(Reply::File(b"<html></html>".to_vec())),
            "malformed",
        ),
        plain(
            "empty signature",
            Script::signature(Reply::File(Vec::new())),
            "malformed",
        ),
        plain(
            "signed file that is no manifest",
            Script::of("statements/revoke-next-by-current.json"),
            "",
        ),
        plain(
            "manifest for another purpose",
            Script::of("manifests/woven-bundle-1.3.0.json"),
            "cannot be used for this update",
        ),
        (
            "replay",
            Script::of(RELEASE_1_3),
            json!({ "highest_seen": { signer(): "1.4.0" } }),
            "already seen",
        ),
        (
            "below the floor",
            Script::of(RELEASE_1_3),
            json!({ "highest_floor": { signer(): "1.4.0" } }),
            "below the minimum",
        ),
        plain(
            "major jump",
            Script::of("manifests/release-3.0.0.json"),
            "more than one major",
        ),
        plain(
            "redirect to a private address",
            elsewhere("http://10.0.0.9/m.json"),
            "destination refused",
        ),
        plain(
            "redirect to a link-local address",
            elsewhere("https://169.254.169.254/latest/meta-data"),
            "destination refused",
        ),
        plain(
            "redirect to a private name",
            elsewhere("https://private.invalid/m.json"),
            "private address",
        ),
        plain(
            "redirect to plain http",
            elsewhere("http://example.invalid/m.json"),
            "destination refused",
        ),
        plain("redirect loop", elsewhere("/m.json"), "redirects"),
        plain(
            "signature redirected to a private address",
            Script::signature(Reply::To("http://10.0.0.9/m.json.minisig2".into())),
            "destination refused",
        ),
        plain(
            "oversized manifest",
            Script::manifest(Reply::File(vec![b' '; MAX_MANIFEST_BYTES + 1])),
            "larger than",
        ),
        plain(
            "oversized signature",
            Script::signature(Reply::File(vec![b' '; MAX_SIGNATURE_BYTES + 1])),
            "larger than",
        ),
    ]
}

fn assert_refused(what: &str, checks: &Checks, run: &CheckRun, why: &str) {
    let Checked::Refused { error, alert } = &run.checked else {
        panic!("{what}: {run:?}");
    };
    assert!(error.contains(why), "{what}: {error}");
    assert!(*alert, "{what}");
    let cache = checks.checker.cached();
    assert_eq!((cache.manifest, cache.latest), (None, None), "{what}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_answer_never_leads_to_the_fallback() {
    let fallback = Host::serve(Script::of(RELEASE_1_3)).await;
    for (what, script, trust, why) in refusals() {
        let default = Host::serve(script).await;
        let checks = Checks::new(&default.url, &fallback.url).trusting(&trust);
        let run = checks.run().await;
        assert_refused(what, &checks, &run, why);
        assert_eq!(kind(&run), Some(UpdateSourceKind::Default), "{what}");
        assert_eq!(run.fallback_reason, None, "{what}");
        assert_eq!(fallback.hits(), 0, "{what}: the fallback was asked");
    }
    let checks = Checks::new("https://private.invalid/m.json", &fallback.url);
    let run = checks.run().await;
    assert_refused("private default name", &checks, &run, "private address");
    assert_eq!(fallback.hits(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_fallback_is_verified_like_the_default_address() {
    let gone = Host::serve(Script::manifest(Reply::Status(404, 0)))
        .await
        .url;
    for (what, script, trust, why) in refusals() {
        let fallback = Host::serve(script).await;
        let checks = Checks::new(&gone, &fallback.url).trusting(&trust);
        // A hanging fallback keeps its full time limit, which this test does not wait for.
        if what == "mismatch, then silence" {
            continue;
        }
        let run = checks.run().await;
        assert_refused(what, &checks, &run, why);
        assert_eq!(kind(&run), Some(UpdateSourceKind::Fallback), "{what}");
        assert!(run.fallback_reason.unwrap().contains(&gone), "{what}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_up_to_date_answer_is_an_answer() {
    let default = Host::serve(Script::of(RELEASE_1_3)).await;
    let fallback = Host::serve(Script::of(RELEASE_1_4)).await;
    let run = Checks::new(&default.url, &fallback.url)
        .run_at("1.3.0")
        .await;
    assert_eq!(run.checked, Checked::UpToDate);
    assert_eq!(kind(&run), Some(UpdateSourceKind::Default));
    assert_eq!(fallback.hits(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mismatch_that_heals_needs_no_fallback() {
    let script = Script(
        vec![file(RELEASE_1_3), file(RELEASE_1_4)],
        Script::of(RELEASE_1_4).1,
    );
    let default = Host::serve(script).await;
    let fallback = Host::serve(Script::of(RELEASE_1_3)).await;
    let run = Checks::new(&default.url, &fallback.url).run().await;
    assert_eq!(offered(&run), Some("1.4.0"));
    assert_eq!((default.hits(), fallback.hits()), (4, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn when_no_address_answers_one_failure_names_both() {
    let default = Host::serve(Script::manifest(Reply::Status(404, 0))).await;
    let fallback = Host::serve(Script::manifest(Reply::Status(503, 0))).await;
    let checks = Checks::new(&default.url, &fallback.url);
    let run = checks.run().await;
    let Checked::Failed(error) = &run.checked else {
        panic!("{run:?}");
    };
    for part in [
        format!("{} answered 404", default.url),
        format!("{} answered 503", fallback.url),
    ] {
        assert!(error.contains(&part), "{error}");
    }
    assert_eq!((run.source, run.fallback_reason), (None, None));
    assert_eq!(checks.checker.cached().error.as_ref(), Some(error));
    assert_eq!((default.hits(), fallback.hits()), (1, 1));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fallback_that_is_behind_a_known_release_is_refused() {
    let default = Host::serve(Script(
        vec![file(RELEASE_1_4), Reply::Status(503, 0)],
        Script::of(RELEASE_1_4).1,
    ))
    .await;
    let fallback = Host::serve(Script::of(RELEASE_1_3)).await;
    // With 1.3.0 installed the stale manifest must not read as "up to date" either.
    for installed in ["1.2.0", "1.3.0"] {
        let mut checks = Checks::new(&default.url, &fallback.url);
        default.asked.lock().unwrap().clear();
        assert_eq!(offered(&checks.run_at(installed).await), Some("1.4.0"));
        let run = checks.run_at(installed).await;
        assert!(
            matches!(&run.checked, Checked::Refused { error, alert: true } if error.contains("1.4.0, which was already seen")),
            "{installed}: {run:?}"
        );
        let cache = checks.checker.cached();
        assert_eq!(cache.latest.unwrap().version, "1.4.0");

        // Once the key behind the known release is revoked, that release holds nothing back.
        checks = checks.trusting(&json!({ "revoked_key_ids": [cache.latest_signer.unwrap()] }));
        let run = checks.run_at("1.2.0").await;
        assert_eq!(offered(&run), Some("1.3.0"), "{run:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_build_without_a_fallback_asks_one_address() {
    let gone = nobody();
    // The same address twice is no second source.
    for fallback in ["", gone.as_str()] {
        let run = Checks::new(&gone, fallback).run().await;
        let Checked::Failed(error) = &run.checked else {
            panic!("{run:?}");
        };
        assert!(!error.contains("fallback"), "{error}");
    }
    let fallback = Host::serve(Script::of(RELEASE_1_3)).await;
    let run = Checks::new("", &fallback.url).run().await;
    assert!(matches!(run.checked, Checked::Skipped(_)), "{run:?}");
    assert_eq!(fallback.hits(), 0);
}

async fn settings(world: &World, env: &[(&str, &str)]) -> Arc<Settings> {
    let store = woven_support::store_for(world.db(), world.app.dir.path()).await;
    Settings::load(
        world.db().clone(),
        Arc::new(store),
        Arc::clone(&world.app.state.events),
        SettingsRegistry::production().build().unwrap(),
        env.iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<Vec<_>>(),
    )
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_address_an_admin_set_is_the_only_one() {
    with_each_backend(|db, _| async move {
        let (world, _) = woven_support::rig(db).await;
        let fallback = Host::serve(Script::of(RELEASE_1_3)).await;
        let gone = nobody().replace("http://", "https://");
        let default = gone.as_str();

        let unset = settings(&world, &[]).await;
        let checks = Checks::with_settings(default, &fallback.url, Some(unset));
        assert_eq!(kind(&checks.run().await), Some(UpdateSourceKind::Fallback));
        let hits = fallback.hits();

        let forced = |url: &'static str| ("GW_SETTING__UPDATES__MANIFEST_URL", url);
        let env = settings(&world, &[forced("https://gone.invalid/m.json")]).await;
        let empty = settings(&world, &[forced("")]).await;
        // Set on purpose to the default address.
        let stored = settings(&world, &[]).await;
        let change = [("updates.manifest_url".to_owned(), json!(default))].into();
        let prepared = stored.prepare(&change).unwrap();
        stored.apply(prepared, None).await.unwrap();

        for (what, settings, url) in [
            ("environment", env, "https://gone.invalid/m.json"),
            ("stored", stored, default),
        ] {
            let checks = Checks::with_settings(default, &fallback.url, Some(settings));
            let (source, second) = checks.checker.sources();
            assert_eq!(
                (source.kind, source.url.as_str(), second),
                (UpdateSourceKind::Setting, url, None),
                "{what}"
            );
            let run = checks.run().await;
            assert!(matches!(run.checked, Checked::Failed(_)), "{what}: {run:?}");
        }
        let checks = Checks::with_settings(default, &fallback.url, Some(empty));
        let run = checks.run().await;
        assert!(matches!(run.checked, Checked::Skipped(_)), "{run:?}");
        assert_eq!(fallback.hits(), hits, "the fallback was asked");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn woven_hosts_on_the_release_source_get_the_release_of_the_fallback() {
    with_each_backend(|db, _| async move {
        let (world, _) = woven_support::rig(db).await;
        let release = [("GW_SETTING__UPDATES__WOVEN_SOURCE", "release")];
        let settings = settings(&world, &release).await;
        for (script, state, reason) in [
            (Script::of(RELEASE_1_3), UpdateState::Available, None),
            (
                Script::of("manifests/release-1.3.0-foreign.json"),
                UpdateState::Unavailable,
                Some(reasons::NO_MANIFEST),
            ),
        ] {
            let fallback = Host::serve(script).await;
            let checks = Checks::new(&nobody(), &fallback.url);
            checks.run().await;
            let targets = SourceTargets::new(
                Arc::new(BundledWoven::new(None, v("1.2.0"))),
                Some(Arc::clone(&settings)),
                checks.dir.path().join("update-check.json"),
                checks.dir.path().join("absent-status.json"),
            );
            targets.refresh_release().await;
            let status = targets.status(&UpdateQuery {
                woven_version: "1.2.0",
                install_kind: InstallKind::Deb,
                target: "x86_64-unknown-linux-musl",
                failed_versions: &[],
            });
            assert_eq!((status.state, status.reason.as_deref()), (state, reason));
        }
    })
    .await;
}

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn the_log_names_the_address_that_answered_and_why_the_first_did_not() {
    crate::process::require_own_process();
    let capture = Capture::default();
    let sink = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || sink.clone())
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let default = Host::serve(Script::manifest(Reply::Status(404, 0))).await;
    let fallback = Host::serve(Script::of(RELEASE_1_3)).await;
    Checks::new(&default.url, &fallback.url).run().await;
    let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    let line = |text: &str| log.lines().find(|l| l.contains(text)).unwrap_or_default();
    let asked = line("asking the fallback");
    assert!(
        asked.contains("WARN") && asked.contains(&format!("{} answered 404", default.url)),
        "{log}"
    );
    assert!(line("was answered").contains(&fallback.url), "{log}");
}
