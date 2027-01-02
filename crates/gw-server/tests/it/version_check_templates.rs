//! Version checks that build addresses, versions and file names, and hashes read from a file of
//! the vendor. The answers have the shape of the vendors named in each test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::http::{Method, StatusCode};
use gw_common::net::{HostAllowlist, NetClientBuilder, SharedAllowlist};
use gw_db::Db;
use gw_db::repo::game_files::{GameFileRepo, GameFileRow, SqlGameFileRepo};
use gw_db::repo::games::{GameRepo, GameVersionRow, SqlGameRepo};
use gw_server::auth::{hex, now, timestamp};
use gw_server::catalog::manual::files::HashAlgo;
use gw_server::catalog::manual::version_check::{
    CheckReport, CheckSetup, Fetcher, Follow, HashFile, OsNames, VersionCheckConfig,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::authz::Who;
use crate::game_files_api::{
    Reply, files, give_server, job, new_game, reply, run, send, serve, set_setting,
};
use crate::harness::with_each_backend;
use crate::woven_support::rig;

const PACKAGE: &[u8] = b"pretend this is an archive";

fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn config(port: u16, path: &str, version: &str) -> VersionCheckConfig {
    VersionCheckConfig {
        url: format!("http://127.0.0.1:{port}{path}"),
        version_selector: version.to_owned(),
        version_pattern: None,
        os_names: None,
        download_url_selector: None,
        hash_selector: None,
        hash_algo: HashAlgo::Sha256,
        follow: None,
        values: BTreeMap::new(),
        version_template: None,
        download_url_template: None,
        file_name_template: None,
        hash_file: None,
    }
}

fn at(port: u16, path: &str) -> String {
    format!("http://127.0.0.1:{port}{path}")
}

fn names(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    let owned = |(name, selector): &(&str, &str)| ((*name).to_owned(), (*selector).to_owned());
    pairs.iter().map(owned).collect()
}

fn setup(auto_fetch: bool, config: VersionCheckConfig) -> CheckSetup {
    CheckSetup {
        enabled: true,
        auto_fetch,
        allowed_download_hosts: vec!["127.0.0.1".to_owned()],
        config,
    }
}

fn fetcher() -> Fetcher {
    let allow = SharedAllowlist::new(HostAllowlist::parse(&["127.0.0.1"]).0);
    Fetcher::with_builder(NetClientBuilder::new(allow.clone()), allow)
}

async fn evaluate(config: VersionCheckConfig) -> CheckReport {
    let setup = setup(false, config);
    fetcher().with_plain_http().evaluate(&setup).await
}

fn not_found() -> Reply {
    Reply {
        status: 404,
        location: None,
        body: Vec::new(),
    }
}

#[tokio::test]
async fn an_address_from_three_versions_is_built() {
    // Fabric: the newest stable game, loader and installer, and no hash anywhere.
    let port = serve(|_, _| {
        reply(
            json!({
                "game": [{"version": "26w01a", "stable": false}, {"version": "1.21.4", "stable": true}],
                "loader": [{"version": "0.16.9", "stable": true}],
                "installer": [{"version": "1.0.2", "stable": false}, {"version": "1.0.1", "stable": true}],
            })
            .to_string(),
        )
    })
    .await;
    let mut config = config(port, "/v2/versions", "$.game[?@.stable==true].version");
    config.values = names(&[
        ("loader", "$.loader[?@.stable==true].version"),
        ("installer", "$.installer[?@.stable==true].version"),
    ]);
    config.version_template = Some("{version}-{loader}".to_owned());
    config.download_url_template = Some(at(
        port,
        "/loader/{version}/{loader}/{installer}/server/jar",
    ));
    config.file_name_template = Some("fabric-server-{version}.jar".to_owned());
    let report = evaluate(config).await;
    assert_eq!(report.errors, Vec::<String>::new());
    assert_eq!(report.version.as_deref(), Some("1.21.4-0.16.9"));
    assert_eq!(
        report.download_url,
        Some(at(port, "/loader/1.21.4/0.16.9/1.0.1/server/jar"))
    );
    assert_eq!(
        report.file_name.as_deref(),
        Some("fabric-server-1.21.4.jar")
    );
    assert_eq!(report.hash, None);
}

#[tokio::test]
async fn a_second_address_is_built_and_every_build_is_a_version() {
    // Paper: the builds of a version have an address of their own.
    let digest = sha256(PACKAGE);
    let hash = digest.clone();
    let port = serve(move |port, path| {
        match path {
        "/v3/versions" => reply(
            json!({"versions": [{"version": {"id": "1.21.4", "support": {"status": "SUPPORTED"}}}]})
                .to_string(),
        ),
        "/v3/versions/1.21.4/builds" => reply(
            json!([
                {"id": 131, "channel": "BETA", "downloads": {}},
                {"id": 130, "channel": "STABLE", "downloads": {"server:default": {
                    "name": "paper-1.21.4-130.jar",
                    "checksums": {"sha256": hash},
                    "url": format!("http://127.0.0.1:{port}/objects/paper-1.21.4-130.jar"),
                }}},
            ])
            .to_string(),
        ),
        _ => not_found(),
    }
    })
    .await;
    let mut config = config(
        port,
        "/v3/versions",
        "$.versions[?@.version.support.status=='SUPPORTED'].version.id",
    );
    config.follow = Some(Follow {
        url_template: Some(at(port, "/v3/versions/{version}/builds")),
        ..Follow::default()
    });
    config.values = names(&[("build", "$[?@.channel=='STABLE'].id")]);
    config.version_template = Some("{version}-{build}".to_owned());
    let stable = "$[?@.channel=='STABLE'].downloads['server:default']";
    config.download_url_selector = Some(format!("{stable}.url"));
    config.hash_selector = Some(format!("{stable}.checksums.sha256"));
    let report = evaluate(config).await;
    assert_eq!(report.errors, Vec::<String>::new());
    assert_eq!(report.version.as_deref(), Some("1.21.4-130"));
    assert_eq!(
        report.follow_url,
        Some(at(port, "/v3/versions/1.21.4/builds"))
    );
    assert_eq!(report.file_name.as_deref(), Some("paper-1.21.4-130.jar"));
    assert_eq!(report.hash, Some(digest));
}

#[tokio::test]
async fn a_github_release_gives_a_hash_with_its_algorithm() {
    let digest = sha256(PACKAGE);
    let published = format!("sha256:{digest}");
    let port = serve(move |_, _| {
        reply(
            json!({"tag_name": "v2026.10.3.1", "assets": [
                {"name": "ExampleMod.zip", "digest": "sha256:00", "browser_download_url": "https://github.com/x/ExampleMod.zip"},
                {"name": "tool-linux-x64.zip", "digest": published, "browser_download_url": "https://github.com/x/tool-linux-x64.zip"},
            ]})
            .to_string(),
        )
    })
    .await;
    let mut config = config(port, "/releases/latest", "$.tag_name");
    config.download_url_selector =
        Some("$.assets[?@.name=='tool-linux-x64.zip'].browser_download_url".to_owned());
    config.hash_selector = Some("$.assets[?@.name=='tool-linux-x64.zip'].digest".to_owned());
    let report = evaluate(config.clone()).await;
    assert_eq!(report.errors, Vec::<String>::new());
    assert_eq!(report.hash, Some(digest));
    config.hash_algo = HashAlgo::Sha1;
    let report = evaluate(config).await;
    assert_eq!(report.errors, ["hash_selector: not a SHA-1 digest"]);
}

#[tokio::test]
async fn what_the_vendor_sends_cannot_steer_the_address() {
    for version in [
        "../../other",
        "1.2/..",
        "1.2?x=",
        "..",
        "1 2",
        "a@b.example",
    ] {
        let port = serve(move |_, _| reply(json!({ "v": version }).to_string())).await;
        let mut config = config(port, "/v", "$.v");
        config.download_url_template = Some(at(port, "/files/{version}/game.zip"));
        let report = evaluate(config).await;
        assert_eq!(report.download_url, None, "{version}");
        assert_eq!(report.errors.len(), 1, "{version}: {:?}", report.errors);
    }
}

#[tokio::test]
async fn built_addresses_are_never_asked_over_plain_http() {
    let port = serve(|_, path| {
        assert_eq!(path, "/v", "only the first address may be asked");
        reply(json!({ "v": "1.0" }).to_string())
    })
    .await;
    let mut config = config(port, "/v", "$.v");
    config.download_url_template = Some(at(port, "/{version}.zip"));
    let follow = VersionCheckConfig {
        follow: Some(Follow {
            url_template: Some(at(port, "/{version}.json")),
            ..Follow::default()
        }),
        ..config.clone()
    };
    for config in [config, follow] {
        let report = fetcher().evaluate(&setup(false, config)).await;
        assert!(
            report.errors[0].contains("must start with https://"),
            "{:?}",
            report.errors
        );
        assert_eq!(report.download_url, None);
    }
}

/// Factorio: a fixed page that redirects to the package, and one list with all hashes.
fn factorio(port: u16) -> CheckSetup {
    let mut config = config(port, "/api/latest-releases", "$.stable.headless");
    config.download_url_template = Some(at(port, "/get-download/{version}/headless/linux64"));
    config.file_name_template = Some("factorio-headless_linux_{version}.tar.gz".to_owned());
    config.hash_file = Some(HashFile {
        url_template: format!("http://127.0.0.1:{port}/download/sha256sums/"),
    });
    setup(true, config)
}

async fn serve_factorio(hash: String) -> u16 {
    serve(move |port, path| match path {
        "/api/latest-releases" => {
            reply(json!({"stable": {"headless": "2.0.28", "demo": "2.0.20"}}).to_string())
        }
        "/download/sha256sums/" => reply(format!(
            "{}  factorio_linux_2.0.28.tar.gz\n{hash}  factorio-headless_linux_2.0.28.tar.gz\n",
            "0".repeat(64)
        )),
        "/get-download/2.0.28/headless/linux64" => Reply {
            status: 302,
            location: Some(format!("http://127.0.0.1:{port}/releases/x.tar.gz?key=1")),
            body: Vec::new(),
        },
        "/releases/x.tar.gz?key=1" => reply(PACKAGE),
        _ => not_found(),
    })
    .await
}

async fn store(db: &Db, game: &str, by: &str, setup: &CheckSetup) {
    let row = setup.to_row(game, Some(by), &timestamp(now()));
    let repo = SqlGameFileRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { repo.put_check_in(tx, &row).await }))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_is_checked_against_the_list_of_the_vendor() {
    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db.clone()).await;
        set_setting(&world, "net.allowed_private_hosts", json!(["127.0.0.1"])).await;
        let game = new_game(&world, "Listed").await;
        give_server(&world, &game).await;
        let me = world.admin.0.id.clone();
        let job = job(&world, Arc::clone(&settings)).with_fetcher(Fetcher::new().with_plain_http());

        let port = serve_factorio(sha256(b"another file")).await;
        store(&db, &game, &me, &factorio(port)).await;
        let message = run(&job).await;
        assert!(message.contains("1 failed"), "{message}");
        assert_eq!(files(&world, &game).await.len(), 0);

        let port = serve_factorio(sha256(PACKAGE)).await;
        store(&db, &game, &me, &factorio(port)).await;
        let message = run(&job).await;
        assert!(message.contains("0 failed"), "{message}");
        let listed = files(&world, &game).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["version"], "2.0.28");
        assert_eq!(
            listed[0]["filename"],
            "factorio-headless_linux_2.0.28.tar.gz"
        );
        assert_eq!(listed[0]["format"], "tar_gz");
        assert_eq!(listed[0]["sha256"], sha256(PACKAGE));
    })
    .await;
}

fn os_names(windows: &str, linux: &str) -> OsNames {
    OsNames {
        windows: Some(windows.to_owned()),
        linux: Some(linux.to_owned()),
    }
}

#[tokio::test]
async fn a_version_in_a_file_name_leads_to_one_address_per_system() {
    // Bedrock: only addresses, the version is part of the last one.
    let port = serve(|_, _| {
        reply(
            json!({"result": {"links": [
                {"downloadType": "serverBedrockWindows",
                 "downloadUrl": "https://www.minecraft.net/bedrockdedicatedserver/bin-win/bedrock-server-1.26.71.1.zip"},
                {"downloadType": "serverBedrockLinux",
                 "downloadUrl": "https://www.minecraft.net/bedrockdedicatedserver/bin-linux/bedrock-server-1.26.71.1.zip"},
            ]}})
            .to_string(),
        )
    })
    .await;
    let links = "$.result.links[?@.downloadType=='serverBedrockLinux'].downloadUrl";
    let mut config = config(port, "/links", links);
    config.version_pattern = Some("bedrock-server-{version}.zip".to_owned());
    config.os_names = Some(os_names("win", "linux"));
    config.download_url_template = Some(at(port, "/bin-{os}/bedrock-server-{version}.zip"));
    let report = evaluate(config.clone()).await;
    assert_eq!(report.errors, Vec::<String>::new());
    assert_eq!(report.version.as_deref(), Some("1.26.71.1"));
    assert_eq!(report.download_url, None);
    let urls: Vec<_> = (report.systems.iter())
        .map(|s| (&*s.os, s.download_url.clone(), s.hash.clone()))
        .collect();
    assert_eq!(
        urls,
        [
            (
                "windows",
                Some(at(port, "/bin-win/bedrock-server-1.26.71.1.zip")),
                None
            ),
            (
                "linux",
                Some(at(port, "/bin-linux/bedrock-server-1.26.71.1.zip")),
                None
            ),
        ]
    );
    config.version_pattern = Some("other-{version}.zip".to_owned());
    let report = evaluate(config).await;
    assert_eq!((report.version, report.systems), (None, Vec::new()));
    assert!(report.errors[0].starts_with("version_pattern"));
}

#[tokio::test(flavor = "multi_thread")]
async fn each_system_gets_its_own_file() {
    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db.clone()).await;
        set_setting(&world, "net.allowed_private_hosts", json!(["127.0.0.1"])).await;
        let game = new_game(&world, "Two systems").await;
        give_server(&world, &game).await;
        let me = world.admin.0.id.clone();
        let job = job(&world, Arc::clone(&settings)).with_fetcher(Fetcher::new().with_plain_http());
        // One asset per system, as TShock and BeamMP publish them. The digest of the Linux one
        // is wrong at first.
        let serve_release = |linux: String| {
            serve(move |port, path| {
                let asset = |name: &str, digest: &str| {
                    json!({"name": name, "digest": format!("sha256:{digest}"),
                           "browser_download_url": format!("http://127.0.0.1:{port}/{name}")})
                };
                match path {
                    "/latest" => reply(
                        json!({"tag_name": "6.2", "assets": [
                            asset("Game-6.2-linux-x64.zip", &linux),
                            asset("Game-6.2-win-x64.zip", &sha256(b"for windows")),
                        ]})
                        .to_string(),
                    ),
                    "/Game-6.2-linux-x64.zip" => reply(PACKAGE),
                    "/Game-6.2-win-x64.zip" => reply(b"for windows".to_vec()),
                    _ => not_found(),
                }
            })
        };
        let release = |port| {
            let mut config = config(port, "/latest", "$.tag_name");
            let asset = "$.assets[?@.name=='Game-{version}-{os}.zip']";
            config.download_url_selector = Some(format!("{asset}.browser_download_url"));
            config.hash_selector = Some(format!("{asset}.digest"));
            config.os_names = Some(os_names("win-x64", "linux-x64"));
            setup(true, config)
        };
        let port = serve_release(sha256(b"other")).await;
        store(&db, &game, &me, &release(port)).await;
        let message = run(&job).await;
        assert!(message.contains("1 failed"), "{message}");
        let listed = files(&world, &game).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(
            (&listed[0]["os"], &listed[0]["is_current"]),
            (&json!("windows"), &json!(true))
        );

        let port = serve_release(sha256(PACKAGE)).await;
        store(&db, &game, &me, &release(port)).await;
        for _ in 0..2 {
            let message = run(&job).await;
            assert!(message.contains("0 failed"), "{message}");
            let listed = files(&world, &game).await;
            assert_eq!(listed.len(), 2);
            for file in &listed {
                assert_eq!(
                    (&file["version"], &file["is_current"]),
                    (&json!("6.2"), &json!(true))
                );
            }
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn names_of_systems_are_validated() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let game = new_game(&world, "Systems").await;
        let path = format!("/api/v1/games/{game}/version-check");
        let good = json!({
            "enabled": true,
            "allowed_download_hosts": ["www.example.com"],
            "config": {
                "url": "https://www.example.com/v",
                "version_selector": "$.v",
                "version_pattern": "game-{version}.zip",
                "os_names": { "windows": "win", "linux": "linux-x64" },
                "download_url_template": "https://www.example.com/{version}/{os}.zip",
            },
        });
        let (status, saved) =
            send(&world, Who::Admin, Method::PUT, &path, Some(good.clone())).await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        for (field, value, part) in [
            ("version_pattern", json!("a/{version}"), "version_pattern"),
            ("os_names", json!({}), "names no system"),
            ("os_names", json!({ "linux": "a/b" }), "not a plain name"),
            (
                "os_names",
                json!({ "linux": "'] | $[?@.x=='" }),
                "not a plain name",
            ),
            ("os_names", Value::Null, "not a known value"),
            (
                "download_url_template",
                json!("https://www.example.com/{version}"),
                "must contain {os}",
            ),
            (
                "download_url_template",
                json!("https://{os}.example.com/a"),
                "fixed host",
            ),
            ("hash_selector", json!("$.sha256"), "its own hash"),
            ("values", json!({ "os": "$.os" }), "not a usable name"),
            (
                "version_template",
                json!("{version}-{os}"),
                "not a known value",
            ),
        ] {
            let mut body = good.clone();
            body["config"][field] = value;
            let (status, error) = send(&world, Who::Admin, Method::PUT, &path, Some(body)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{field}");
            assert!(error.to_string().contains(part), "{field}: {error}");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_hash_a_new_version_is_only_announced() {
    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db.clone()).await;
        set_setting(&world, "net.allowed_private_hosts", json!(["127.0.0.1"])).await;
        let game = new_game(&world, "Announced").await;
        give_server(&world, &game).await;
        let port = serve(|_, _| reply(json!({ "v": "1.5" }).to_string())).await;
        let mut config = config(port, "/v", "$.v");
        config.download_url_template = Some(at(port, "/game-{version}.zip"));
        let me = world.admin.0.id.clone();
        store(&db, &game, &me, &setup(false, config)).await;
        let job = job(&world, Arc::clone(&settings)).with_fetcher(Fetcher::new().with_plain_http());
        let message = run(&job).await;
        assert!(message.contains("1 new versions, 0 failed"), "{message}");
        assert_eq!(files(&world, &game).await.len(), 0);
        let path = "/api/v1/notifications";
        let (_, notes) = send(&world, Who::Admin, Method::GET, path, None).await;
        let wanted = format!("Get it from http://127.0.0.1:{port}/game-1.5.zip");
        assert!(notes.to_string().contains(&wanted), "{notes}");
    })
    .await;
}

async fn stored(db: &Db, game: &str, version: &str, os: &str) {
    let id = gw_db::new_id();
    let row = GameFileRow {
        id: id.clone(),
        game_id: game.to_owned(),
        version: version.to_owned(),
        os: os.to_owned(),
        filename: "game.zip".into(),
        format: "zip".into(),
        size: 1,
        sha256: sha256(b"x"),
        storage_path: format!("files/{game}/{id}"),
        uploaded_by: None,
        created_at: timestamp(now()),
        is_current: false,
        notes: String::new(),
    };
    let repo = SqlGameFileRepo::new(db.clone());
    db.tx(move |tx| {
        Box::pin(async move {
            repo.create_in(tx, &row).await?;
            repo.set_current_in(tx, &row.game_id, &row.id).await
        })
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_for_one_system_does_not_stand_for_the_one_for_all() {
    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db.clone()).await;
        set_setting(&world, "net.allowed_private_hosts", json!(["127.0.0.1"])).await;
        let game = new_game(&world, "One for all").await;
        give_server(&world, &game).await;
        stored(&db, &game, "1.5", "windows").await;
        let hash = sha256(PACKAGE);
        let port = serve(move |_, path| match path {
            "/v" => reply(json!({ "v": "1.5", "hash": hash }).to_string()),
            _ => reply(PACKAGE),
        })
        .await;
        let mut config = config(port, "/v", "$.v");
        config.download_url_template = Some(at(port, "/game-{version}.zip"));
        config.hash_selector = Some("$.hash".to_owned());
        let me = world.admin.0.id.clone();
        store(&db, &game, &me, &setup(true, config)).await;
        let job = job(&world, Arc::clone(&settings)).with_fetcher(Fetcher::new().with_plain_http());
        for _ in 0..2 {
            let message = run(&job).await;
            assert!(message.contains("0 failed"), "{message}");
            let listed = files(&world, &game).await;
            let mut systems: Vec<_> = listed.iter().map(|f| f["os"].as_str().unwrap()).collect();
            systems.sort_unstable();
            assert_eq!(systems, ["", "windows"]);
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_version_that_every_system_has_is_not_announced_again() {
    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db.clone()).await;
        set_setting(&world, "net.allowed_private_hosts", json!(["127.0.0.1"])).await;
        // Only for Linux.
        let game = new_game(&world, "Known").await;
        give_server(&world, &game).await;
        stored(&db, &game, "1.5", "linux").await;
        // The last file somebody uploaded was an older one for another system.
        let (games, id) = (SqlGameRepo::new(db.clone()), game.clone());
        db.tx(move |tx| {
            Box::pin(async move {
                let version = GameVersionRow {
                    id: gw_db::new_id(),
                    game_id: id,
                    version: "1.4".into(),
                    build_id: String::new(),
                    detected_at: timestamp(now()),
                    source: "manual_upload".into(),
                    notes: String::new(),
                    is_current: true,
                };
                games.record_version_in(tx, &version).await
            })
        })
        .await
        .unwrap();
        let port = serve(|_, _| reply(json!({ "v": "1.5" }).to_string())).await;
        let me = world.admin.0.id.clone();
        store(&db, &game, &me, &setup(false, config(port, "/v", "$.v"))).await;
        let job = job(&world, Arc::clone(&settings));
        let message = run(&job).await;
        assert!(message.contains("0 new versions, 0 failed"), "{message}");
        let path = "/api/v1/notifications";
        let (_, notes) = send(&world, Who::Admin, Method::GET, path, None).await;
        assert!(!notes.to_string().contains("1.5 is available"), "{notes}");
        // The game says the newest version all the same.
        let latest = SqlGameRepo::new(db.clone()).get(&game).await.unwrap();
        assert_eq!(latest.latest_version, "1.5");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn setups_with_templates_are_validated() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let game = new_game(&world, "Templates").await;
        let path = format!("/api/v1/games/{game}/version-check");
        let put = async |body: &Value| {
            send(&world, Who::Admin, Method::PUT, &path, Some(body.clone())).await
        };
        let good = json!({
            "enabled": true,
            "auto_fetch": true,
            "allowed_download_hosts": ["www.example.com"],
            "config": {
                "url": "https://www.example.com/v",
                "version_selector": "$.v",
                "follow": { "url_template": "https://www.example.com/{version}/builds" },
                "values": { "build": "$[0].id" },
                "version_template": "{version}-{build}",
                "download_url_template": "https://www.example.com/{version}/{build}/linux",
                "file_name_template": "game-{version}.tar.gz",
                "hash_file": { "url_template": "https://www.example.com/{version}/sha256sums" },
            },
        });
        let (status, saved) = put(&good).await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        let (key, own) = ("config", &good["config"]);
        for (field, value) in own.as_object().unwrap() {
            let mut saved = saved[key][field].clone();
            // The other way to name the second request is not sent.
            if let Some(follow) = saved.as_object_mut() {
                follow.retain(|_, v| !v.is_null());
            }
            assert_eq!(&saved, value, "{field}");
        }
        let elsewhere = json!("https://evil.example.net/{version}");
        let plain = json!("http://www.example.com/{version}");
        for (pointer, value, part) in [
            (
                "/config/download_url_template",
                elsewhere.clone(),
                "allowed_download_hosts",
            ),
            ("/config/download_url_template", plain.clone(), "https://"),
            (
                "/config/download_url_template",
                json!("https://{version}/x"),
                "fixed host",
            ),
            (
                "/config/download_url_template",
                json!("https://www.example.com/{other}"),
                "not a known value",
            ),
            (
                "/config/download_url_template",
                Value::Null,
                "needs a download URL",
            ),
            (
                "/config/download_url_selector",
                json!("$.url"),
                "not together",
            ),
            (
                "/config/hash_file/url_template",
                elsewhere,
                "allowed_download_hosts",
            ),
            ("/config/hash_file/url_template", plain.clone(), "https://"),
            ("/config/hash_file", Value::Null, "auto_fetch"),
            ("/config/hash_selector", json!("$.sha256"), "not together"),
            ("/config/follow/url_template", plain, "https://"),
            // The second answer is not there yet.
            (
                "/config/follow/url_template",
                json!("https://www.example.com/{build}"),
                "not a known value",
            ),
            (
                "/config/follow/url_selector",
                json!("$.url"),
                "config.follow",
            ),
            ("/config/follow", json!({}), "config.follow"),
            ("/config/version_template", json!("{build}"), "must contain"),
            (
                "/config/version_template",
                json!("{version} {build}"),
                "version_template",
            ),
            (
                "/config/file_name_template",
                json!("../{version}"),
                "plain file name",
            ),
            (
                "/config/values",
                json!({ "version": "$.x" }),
                "not a usable name",
            ),
            (
                "/config/values",
                json!({ "Build": "$.x" }),
                "not a usable name",
            ),
            (
                "/config/values",
                json!({ "build": "$.[" }),
                "config.values.build",
            ),
        ] {
            let mut body = good.clone();
            let (parent, name) = pointer.rsplit_once('/').unwrap();
            body.pointer_mut(parent).unwrap()[name] = value.clone();
            let (status, reply) = put(&body).await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "{pointer} {value}: {reply}"
            );
            assert!(
                reply.to_string().contains(part),
                "{pointer} {value}: {reply}"
            );
        }
        let mut many = good;
        many["config"]["values"] = (0..9)
            .map(|i| (format!("v{i}"), json!("$.x")))
            .collect::<serde_json::Map<_, _>>()
            .into();
        assert_eq!(put(&many).await.0, StatusCode::BAD_REQUEST);
    })
    .await;
}
