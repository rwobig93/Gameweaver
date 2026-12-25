//! Security cases of the update and first-install surface that cut across the items that built
//! it: step-up and permission rules for every way to start or configure an update, boot-only
//! settings, the token-gated downloads under flood and tampering, and static guards on the
//! install scripts and the release build.
//!
//! The signed fixtures list files whose bytes cannot be reproduced and no new bundle may be
//! signed, so bundles load through `load_unsigned_for_tests` as in the other Woven modules.
//! The success path of a Woven update from a signed release needs a signer for the minisign 2
//! format, which has no Rust implementation here; the owner-run release dry run covers it.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_support};

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use auth_support::Call;
use authz::{Who, World};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use gw_db::repo::enroll_token_downloads::{EnrollTokenDownloadRepo, SqlEnrollTokenDownloadRepo};
use gw_db::repo::roles::ADMIN_ROLE_ID;
use gw_server::auth::{now, timestamp};
use gw_server::woven::bundle::{BundleStatus, MANIFEST_FILE, SIGNATURE_FILE};
use gw_server::woven::enroll::ENROLL_PATH;
use gw_server::woven::install::INSTALL_LIMIT;
use gw_update::Scope;
use gw_update::manifest::{Artifact, ArtifactKey};
use harness::with_each_backend;
use serde_json::{Value, json};
use totp_rs::{Algorithm, Builder, Secret};
use tower::ServiceExt;
use woven_support::{admin_token, csr, enroll_body, exec, rig, woven};

const LINUX: &str = "x86_64-unknown-linux-musl";

fn sha(bytes: &[u8]) -> String {
    gw_common::hash::digest_reader(bytes, gw_common::hash::HashAlgorithm::Sha256)
        .unwrap()
        .to_hex()
}

fn totp(secret: &str) -> String {
    Builder::new()
        .with_algorithm(Algorithm::SHA1)
        .with_secret(Secret::try_from_base32(secret).unwrap())
        .build()
        .unwrap()
        .generate(u64::try_from(now().unix_timestamp()).unwrap())
        .to_string()
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn repo_file(rel: &str) -> String {
    let path = repo_root().join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

async fn patch(world: &World, cookie: &str, ip: u8, body: Value) -> auth_support::Reply {
    world
        .app
        .send(
            Call::new(Method::PATCH, "/api/v1/settings")
                .ip(ip)
                .cookie(cookie)
                .json(body)
                .build(),
        )
        .await
}

fn code(reply: &auth_support::Reply) -> &str {
    reply.body["code"].as_str().unwrap_or_default()
}

// ----- step-up and permissions ------------------------------------------------------------------

/// Every request that starts an update or changes how updates are found, with the body that
/// reaches the step-up check.
fn update_changes() -> Vec<(Method, &'static str, Value)> {
    vec![
        (
            Method::POST,
            "/api/v1/updates/apply",
            json!({ "version": "9.9.9" }),
        ),
        (Method::POST, "/api/v1/updates/rollback", json!({})),
        (
            Method::PATCH,
            "/api/v1/settings",
            json!({ "updates.auto_install": true }),
        ),
        (
            Method::PATCH,
            "/api/v1/settings",
            json!({ "updates.check_enabled": false }),
        ),
        (
            Method::PATCH,
            "/api/v1/settings",
            json!({ "updates.manifest_url": "https://updates.example.invalid/manifest.json" }),
        ),
        (
            Method::PATCH,
            "/api/v1/settings",
            json!({ "updates.woven_source": "release" }),
        ),
        (
            Method::PATCH,
            "/api/v1/settings",
            json!({ "updates.woven_release_fallback": true }),
        ),
        (
            Method::PATCH,
            "/api/v1/settings",
            json!({ "updates.woven_auto_update": true }),
        ),
    ]
}

async fn send(
    world: &World,
    cookie: &str,
    ip: u8,
    call: &(Method, &str, Value),
) -> auth_support::Reply {
    world
        .app
        .send(
            Call::new(call.0.clone(), call.1)
                .ip(ip)
                .cookie(cookie)
                .json(call.2.clone())
                .build(),
        )
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn updates_and_their_settings_need_a_fresh_second_factor_only_while_the_toggle_is_on() {
    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db.clone()).await;
        let changes = update_changes();

        // A user without MFA is never blocked by the toggle: the request reaches its own checks.
        let admin = world.session_for(Who::Admin).await.unwrap();
        assert!(settings.get::<bool>("auth.stepup.updates").unwrap());
        for call in &changes[..2] {
            let reply = send(&world, &admin, 70, call).await;
            assert_ne!(code(&reply), "mfa_stepup_required", "{}: {reply:?}", call.1);
        }

        // A user with MFA whose second factor is stale must step up for every one of them.
        let (alice, password) = world.app.user_with_roles("alice", &[ADMIN_ROLE_ID]).await;
        let (_, cookie) = world.app.login("alice", &password, 91).await;
        let cookie = cookie.unwrap();
        let begun = world
            .app
            .send(
                Call::post("/api/v1/me/mfa/totp/begin")
                    .cookie(&cookie)
                    .json(json!({ "password": password }))
                    .build(),
            )
            .await;
        let secret = begun.body["secret"].as_str().unwrap().to_owned();
        let confirmed = world
            .app
            .send(
                Call::post("/api/v1/me/mfa/totp/confirm")
                    .cookie(&cookie)
                    .json(json!({ "code": totp(&secret) }))
                    .build(),
            )
            .await;
        assert_eq!(confirmed.status, StatusCode::OK, "{confirmed:?}");
        exec(
            &db,
            "UPDATE sessions SET mfa_verified_at = ? WHERE user_id = ?",
            "UPDATE sessions SET mfa_verified_at = $1 WHERE user_id = $2",
            &timestamp(now() - time::Duration::minutes(11)),
            &alice.id,
        )
        .await;
        for call in &changes {
            let stale = send(&world, &cookie, 92, call).await;
            assert_eq!(
                stale.status,
                StatusCode::FORBIDDEN,
                "{} {}: {stale:?}",
                call.0,
                call.1
            );
            assert_eq!(
                code(&stale),
                "mfa_stepup_required",
                "{} {:?}",
                call.1,
                call.2
            );
        }
        assert!(settings.get::<bool>("updates.check_enabled").unwrap());
        assert!(!settings.get::<bool>("updates.auto_install").unwrap());
        assert_eq!(
            settings.get::<String>("updates.woven_source").unwrap(),
            "server"
        );

        // With the toggle off the same session passes step-up and meets the real checks.
        let toggled = patch(&world, &admin, 70, json!({ "auth.stepup.updates": false })).await;
        assert_eq!(toggled.status, StatusCode::OK, "{toggled:?}");
        for call in &changes {
            let reply = send(&world, &cookie, 92, call).await;
            assert_ne!(code(&reply), "mfa_stepup_required", "{}: {reply:?}", call.1);
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn boot_only_update_settings_are_refused_at_runtime_for_everyone() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let admin = world.session_for(Who::Admin).await.unwrap();
        for (key, value) in [
            ("updates.pg_bin_dir", json!("/usr/bin")),
            ("updates.pg_bin_dir", json!("")),
            ("updates.woven_bundle_dir", json!("/srv/bundle")),
            ("updates.woven_bundle_dir", json!("C:\\bundle")),
        ] {
            let reply = patch(&world, &admin, 71, json!({ key: value })).await;
            assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{key}: {reply:?}");
            assert_eq!(
                reply.body["errors"][key], "is not a runtime setting",
                "{key}"
            );
        }

        // Non-admins holding no update permission cannot even reach the check.
        let operator = world.session_for(Who::Operator).await.unwrap();
        for key in ["updates.pg_bin_dir", "updates.woven_bundle_dir"] {
            let reply = patch(&world, &operator, 72, json!({ key: "/x" })).await;
            assert!(
                matches!(
                    reply.status,
                    StatusCode::FORBIDDEN | StatusCode::BAD_REQUEST
                ),
                "{key}: {reply:?}"
            );
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_woven_update_cannot_name_its_own_artifact() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let admin = world.session_for(Who::Admin).await.unwrap();
        let host = &world.entities.host_own;
        let attempts = [
            json!({ "version": "0.0.0", "artifact_key": "install-sh" }),
            json!({ "version": "0.0.0", "artifact_key": format!("verifier-{LINUX}") }),
            json!({ "version": "0.0.0", "url": "https://attacker.invalid/woven" }),
            json!({ "version": "0.0.0", "sha256": "0".repeat(64), "size": 1 }),
            json!({ "version": "0.0.0", "signature": "x" }),
        ];
        for body in attempts {
            let reply = world
                .app
                .send(
                    Call::post(&format!("/api/v1/hosts/{host}/woven-update"))
                        .cookie(&admin)
                        .json(body.clone())
                        .build(),
                )
                .await;
            assert!(
                reply.status == StatusCode::BAD_REQUEST
                    || reply.status == StatusCode::UNPROCESSABLE_ENTITY,
                "{body}: {reply:?}"
            );
        }
        let bulk = world
            .app
            .send(
                Call::post("/api/v1/hosts/woven-update")
                    .cookie(&admin)
                    .json(json!({ "host_ids": [host], "version": "0.0.0", "artifact_key": "install-sh" }))
                    .build(),
            )
            .await;
        assert!(
            bulk.status == StatusCode::BAD_REQUEST
                || bulk.status == StatusCode::UNPROCESSABLE_ENTITY,
            "{bulk:?}"
        );
    })
    .await;
}

// ----- token-gated downloads --------------------------------------------------------------------

fn files() -> Vec<(String, &'static str, Vec<u8>)> {
    vec![
        (
            format!("woven-tarball-{LINUX}"),
            "gameweaver-woven.tar.gz",
            b"woven tarball bytes".to_vec(),
        ),
        (
            "install-sh".to_owned(),
            "install.sh",
            b"#!/bin/sh\necho install\n".to_vec(),
        ),
    ]
}

/// A bundle dir with the listed files, indexed without a signature check.
async fn load_bundle(world: &World) -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("woven-bundle");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join(MANIFEST_FILE), b"{}").unwrap();
    std::fs::write(dir.join(SIGNATURE_FILE), b"signature").unwrap();
    let mut entries = Vec::new();
    for (key, name, bytes) in files() {
        std::fs::write(dir.join(name), &bytes).unwrap();
        entries.push((
            ArtifactKey::parse(&key).unwrap(),
            Artifact::new(
                Scope::WovenBundle,
                &key,
                name,
                &sha(&bytes),
                bytes.len() as u64,
            )
            .unwrap(),
        ));
    }
    let bundle = world.app.state.woven().unwrap().bundle();
    let status = bundle.load_unsigned_for_tests(dir.clone(), entries).await;
    assert!(matches!(status, BundleStatus::Verified(_)), "{status:?}");
    (root, dir)
}

async fn download(
    world: &World,
    name: &str,
    token: Option<&str>,
    ip: u8,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut request = Request::builder().uri(format!("/woven/v1/install/files/{name}"));
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let mut request = request.body(Body::empty()).unwrap();
    request.extensions_mut().insert(ConnectInfo(SocketAddr::new(
        IpAddr::V4(Ipv4Addr::new(198, 51, 100, ip)),
        50000,
    )));
    let response = gw_server::woven::install::routes()
        .with_state(world.app.state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    (status, headers, body)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_flood_of_bad_tokens_from_one_address_leaves_other_addresses_alone() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let _bundle = load_bundle(&world).await;
        let (token, created) = admin_token(&world).await;
        let id = created["id"].as_str().unwrap().to_owned();

        let mut seen = None;
        for n in 0..INSTALL_LIMIT {
            let bad = format!("{n:064x}");
            let (status, headers, body) = download(&world, "install-sh", Some(&bad), 60).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{n}");
            // Every refusal is the same bytes.
            let this = (status, headers.get(header::CONTENT_TYPE).cloned(), body);
            assert_eq!(*seen.get_or_insert_with(|| this.clone()), this, "{n}");
        }
        // The window answers before it looks at the token: the real token is not even counted.
        let (limited, headers, _) = download(&world, "install-sh", Some(&token), 60).await;
        assert_eq!(limited, StatusCode::TOO_MANY_REQUESTS);
        assert!(headers.contains_key(header::RETRY_AFTER));
        assert_eq!(
            SqlEnrollTokenDownloadRepo::new(world.db().clone())
                .attempts(&id)
                .await
                .unwrap(),
            None
        );

        // Another address downloads and enrolls with the same token.
        let (status, _, body) = download(&world, "install-sh", Some(&token), 61).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, files()[1].2);
        let reply = woven(&world, ENROLL_PATH, &enroll_body(&token, &csr()), 61, None).await;
        assert_eq!(reply.status, StatusCode::OK, "{reply:?}");

        // The flooding address can still enroll with a fresh token: the install window is
        // separate from the enrollment one.
        let (fresh, _) = admin_token(&world).await;
        let reply = woven(&world, ENROLL_PATH, &enroll_body(&fresh, &csr()), 60, None).await;
        assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bundle_file_changed_after_verification_is_never_served() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (_root, dir) = load_bundle(&world).await;
        let (token, _) = admin_token(&world).await;
        let (status, _, body) = download(&world, "install-sh", Some(&token), 62).await;
        assert_eq!((status, body), (StatusCode::OK, files()[1].2.clone()));

        // Same length, other content: the re-hash on open refuses it.
        let planted = vec![b'x'; files()[1].2.len()];
        std::fs::write(dir.join("install.sh"), &planted).unwrap();
        let (status, _, body) = download(&world, "install-sh", Some(&token), 62).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(!body.windows(planted.len()).any(|w| w == planted.as_slice()));

        // The whole bundle is invalid from then on, including its untouched files.
        let status = world.app.state.woven().unwrap().bundle().status();
        assert!(matches!(status, BundleStatus::Invalid { .. }), "{status:?}");
        let (status, _, _) =
            download(&world, &format!("woven-tarball-{LINUX}"), Some(&token), 62).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    })
    .await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_link_planted_in_the_bundle_dir_invalidates_the_bundle() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (_root, dir) = load_bundle(&world).await;
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("install.sh");
        std::fs::write(&target, &files()[1].2).unwrap();
        std::fs::remove_file(dir.join("install.sh")).unwrap();
        std::os::unix::fs::symlink(&target, dir.join("install.sh")).unwrap();

        let mut entries = Vec::new();
        for (key, name, bytes) in files() {
            entries.push((
                ArtifactKey::parse(&key).unwrap(),
                Artifact::new(
                    Scope::WovenBundle,
                    &key,
                    name,
                    &sha(&bytes),
                    bytes.len() as u64,
                )
                .unwrap(),
            ));
        }
        let status = world
            .app
            .state
            .woven()
            .unwrap()
            .bundle()
            .load_unsigned_for_tests(dir.clone(), entries)
            .await;
        assert!(matches!(status, BundleStatus::Invalid { .. }), "{status:?}");
        let (token, _) = admin_token(&world).await;
        let (status, _, _) = download(&world, "install-sh", Some(&token), 63).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    })
    .await;
}

// ----- static guards ----------------------------------------------------------------------------

fn code_lines(text: &str) -> Vec<(usize, &str)> {
    text.lines()
        .enumerate()
        .map(|(i, l)| (i + 1, l.trim()))
        .filter(|(_, l)| !l.is_empty() && !l.starts_with('#'))
        .collect()
}

#[test]
fn the_release_build_never_enables_test_keys() {
    let mut manifests = vec![repo_root().join("Cargo.toml")];
    for entry in std::fs::read_dir(repo_root().join("crates")).unwrap() {
        let manifest = entry.unwrap().path().join("Cargo.toml");
        if manifest.exists() {
            manifests.push(manifest);
        }
    }
    assert!(manifests.len() > 5);
    for manifest in manifests {
        let text = std::fs::read_to_string(&manifest).unwrap();
        let mut section = String::new();
        for (n, line) in code_lines(&text) {
            if line.starts_with('[') {
                section = line.to_owned();
                continue;
            }
            if !line.contains("test-keys") {
                continue;
            }
            let defines_feature = section == "[features]" && line.starts_with("test-keys =");
            let dev_only = section.contains("dev-dependencies");
            assert!(
                defines_feature || dev_only,
                "{}:{n} enables test-keys outside dev-dependencies: {line}",
                manifest.display()
            );
        }
    }
}

#[test]
fn the_checker_runs_only_after_its_hash_matched_the_stamp() {
    let sh = repo_file("packaging/linux/install.sh");
    let lines = code_lines(&sh);

    let first = lines.iter().find(|(_, l)| l.starts_with("VERIFIER="));
    assert_eq!(first.unwrap().1, "VERIFIER=''", "the checker starts unset");
    let assign: Vec<_> = lines
        .iter()
        .filter(|(_, l)| l.starts_with("VERIFIER=") && *l != "VERIFIER=''")
        .collect();
    assert_eq!(assign.len(), 2, "{assign:?}");
    let before = |n: usize, needle: &str| {
        let from = n.saturating_sub(8);
        sh.lines()
            .skip(from)
            .take(n - from)
            .any(|l| l.contains(needle))
    };
    assert!(before(
        assign[0].0,
        "sha_of \"$TMP/verifier/candidate\")\" = \"$V_SHA\""
    ));
    assert!(before(
        assign[1].0,
        "sha_of \"$NOEXEC_DIR/gw-verify\")\" = \"$V_SHA\""
    ));

    let ps1 = repo_file("packaging/windows/install.ps1");
    let created = ps1.matches("[Checker]::new(\"gw-verify\"").count();
    assert_eq!(created, 1, "a checker is built from one place only");
    let at = ps1.find("[Checker]::new(\"gw-verify\"").unwrap();
    let start = ps1[..at]
        .rfind("[object] TryCopy(")
        .expect("built in TryCopy");
    assert!(ps1[start..at].contains("[Platform]::Sha256($copy) -ne $pin.Sha256"));
}

#[test]
fn the_install_scripts_never_run_strings_or_pipe_downloads_into_a_shell() {
    let sh = repo_file("packaging/linux/install.sh");
    for (n, line) in code_lines(&sh) {
        let words: Vec<&str> = line
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            .collect();
        assert!(!words.contains(&"eval"), "install.sh:{n}: {line}");
        for shell in ["sh", "bash", "dash"] {
            assert!(
                !line.contains(&format!("{shell} -c")),
                "install.sh:{n}: {line}"
            );
            let piped = line
                .split('|')
                .skip(1)
                .any(|segment| segment.split_whitespace().next() == Some(shell));
            assert!(!piped, "install.sh:{n}: {line}");
        }
        let enables_trace = line.starts_with("set -")
            && line.split_whitespace().skip(1).any(|a| {
                a.starts_with('-') && !a.starts_with("--") && a.contains('x') || a == "xtrace"
            });
        assert!(!enables_trace, "install.sh:{n}: {line}");
        assert!(
            !line.contains("--token)") && !line.contains("--token="),
            "install.sh:{n}"
        );
    }
    // Every curl call restricts itself to https.
    let curls = sh.matches("curl --silent").count();
    assert!(curls >= 2);
    assert_eq!(sh.matches("--proto '=https'").count(), curls);

    let ps1 = repo_file("packaging/windows/install.ps1");
    for (n, line) in code_lines(&ps1) {
        let lower = line.to_ascii_lowercase();
        assert!(
            !lower.contains("invoke-expression"),
            "install.ps1:{n}: {line}"
        );
        assert!(
            !lower
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|w| w == "iex"),
            "install.ps1:{n}: {line}"
        );
        assert!(
            !lower.contains("servicepointmanager"),
            "install.ps1:{n}: {line}"
        );
        assert!(
            !lower.contains("| sh") && !lower.contains("| bash"),
            "install.ps1:{n}"
        );
    }
    // The token comes from the environment or a prompt, never from a parameter.
    let params = &ps1[ps1.find("param(").unwrap()..];
    let params = &params[..params.find("\n)").unwrap()];
    assert!(!params.to_ascii_lowercase().contains("$token"), "{params}");
}

#[test]
fn the_nsis_minimum_stays_above_the_vulnerable_releases() {
    let env = repo_file("ci/tool-versions.env");
    let min = env
        .lines()
        .find_map(|l| l.strip_prefix("NSIS_MIN_VERSION="))
        .expect("NSIS_MIN_VERSION is pinned");
    let parts: Vec<u32> = min.trim().split('.').map(|p| p.parse().unwrap()).collect();
    assert!(parts >= vec![3, 11], "{min}");
}
