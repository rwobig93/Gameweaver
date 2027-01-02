//! What a newer catalog entry does to the games that follow it, to their servers and to the
//! hosts: which games are linked by themselves, what waits, and how a start brings the change.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::authz::{Case, Relation, Who, World, authz_cases, case};
use crate::catalog_source::{MINECRAFT, Publish, Source, built_in, document};
use crate::harness::with_each_backend;
use crate::profile_layers_api::{
    ENTRY, GAME, LINK, PREVIEW, admin, default_of, finish, insert_profile, insert_server, motd,
    profile_row, send, setup, until,
};
use crate::woven_session::{FakeWoven, Identity, hello, serve, stop};

use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::catalog::{CatalogRepo, SqlCatalogRepo};
use gw_db::repo::commands::{
    CommandFilter, CommandRepo, CommandSort, CommandVisibility, SqlCommandRepo,
};
use gw_db::repo::game_files::{GameFileRepo, SqlGameFileRepo};
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SqlGameServerRepo};
use gw_db::repo::games::{GameManager, GameRepo, MANAGED_CATALOG, MANAGED_UPSTREAM, SqlGameRepo};
use gw_db::repo::licenses::{GameLicenseRepo, SqlGameLicenseRepo};
use gw_db::repo::port_allocations::{PortAllocation, PortAllocationRepo, SqlPortAllocationRepo};
use gw_protocol::command::{CommandKind, DesiredServer, StartProfile};
use gw_protocol::envelope::{Body, capability};
use gw_protocol::event::{CommandResult, Outcome, ResultData};
use gw_server::catalog::link::{Cause, Links};
use gw_server::catalog::profiles::ProfileRules;
use gw_server::catalog::repo_sync::apply::{Applier, Attempt, HeldReason};
use gw_server::catalog::repo_sync::fetch::Site;
use gw_server::catalog::repo_sync::state::{Status, SyncState};
use gw_server::error::ApiError;
use gw_server::jobs::Progress;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// The default profile and version check as v0.1.0 and v0.2.0 added them.
const RELEASED: &str = include_str!("../../src/catalog/released/minecraft-java-0.1.0.json");
pub(crate) const UPDATE: &str = "/api/v1/games/00000000-0000-7000-8000-0000000000e1/catalog-update";
const UPDATES: &str = "/api/v1/catalog/updates";
const STATUS: &str = "/api/v1/catalog/status";

pub(crate) fn plain() -> Value {
    json!({ "schema_version": 1 })
}

fn released() -> Value {
    document(RELEASED)["definition"].clone()
}

/// A server whose game has `default`, and the sync.
async fn source(db: &Db, default: &Value) -> Source {
    Source::new(setup(db, default).await).await
}

/// The same with the game linked to the entry of publish 1.
pub(crate) async fn linked(db: &Db) -> Source {
    let source = source(db, &released()).await;
    source.publish("github", &Publish::new(1));
    let report = source.run().await;
    assert_eq!(report.applied.linked, 1, "{report}");
    source
}

async fn manager(db: &Db) -> GameManager {
    SqlGameRepo::new(db.clone()).manager(GAME).await.unwrap()
}

async fn server_row(db: &Db, id: &str) -> GameServerRow {
    SqlGameServerRepo::new(db.clone()).get(id).await.unwrap()
}

pub(crate) async fn effective(world: &World, server: &str) -> Value {
    let path = format!("/api/v1/servers/{server}/effective-config");
    let (status, body) = admin(world)(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// The message of the day of `server` and the layer that sets it.
async fn message(world: &World, server: &str) -> (String, String) {
    let body = effective(world, server).await;
    let items = body["resolved"]["resources"][2]["items"].clone();
    let item = items
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["item"]["key"] == "motd")
        .unwrap();
    (
        item["item"]["value"].as_str().unwrap().to_owned(),
        item["provenance"].as_str().unwrap().to_owned(),
    )
}

/// Publish `sequence` with a changed Minecraft entry.
pub(crate) fn changed(sequence: u64, change: impl FnOnce(&mut Value)) -> Publish {
    Publish::new(sequence).edit(ENTRY, change)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_of_an_earlier_release_is_linked_and_its_servers_keep_every_setting() {
    with_each_backend(|db, _| async move {
        let source = source(&db, &released()).await;
        let host = source.world.entities.host_own.clone();
        let shared = insert_profile(&db, &profile_row("shared", &motd("shared"))).await;
        let own = insert_server(&db, &host, &motd("own"), None).await;
        let inherits = insert_server(&db, &host, &plain(), Some(&shared)).await;
        let neither = insert_server(&db, &host, &plain(), None).await;
        let servers = [&own, &inherits, &neither];
        let mut before = Vec::new();
        for id in servers {
            let resolved = effective(&source.world, id).await["resolved"].clone();
            before.push((server_row(&db, id).await, resolved));
        }

        source.publish("github", &Publish::new(1));
        let report = source.run().await;
        assert_eq!(
            (report.applied.linked, report.applied.left),
            (1, 0),
            "{report}"
        );
        assert_eq!(
            manager(&db).await,
            GameManager::linked(MANAGED_CATALOG, ENTRY)
        );
        for (id, (row, resolved)) in servers.into_iter().zip(before) {
            assert_eq!(server_row(&db, id).await, row);
            assert_eq!(effective(&source.world, id).await["resolved"], resolved);
        }
        // What nobody filled in comes from the entry, and the name somebody chose stays.
        let game = SqlGameRepo::new(db.clone()).get(GAME).await.unwrap();
        assert_eq!(game.name, "Block Game");
        assert!(game.description.contains("Mojang"));
        let check = SqlGameFileRepo::new(db.clone()).check(GAME).await.unwrap();
        assert!(check.is_some_and(|c| c.auto_fetch));
        // The license comes with the entry, also for a game linked before licenses were recorded.
        let licenses = SqlGameLicenseRepo::new(db.clone());
        let license = licenses.url(GAME).await.unwrap();
        assert!(
            license
                .as_ref()
                .is_some_and(|url| url.starts_with("https://"))
        );
        let repo = licenses.clone();
        db.tx(move |tx| Box::pin(async move { repo.set_in(tx, GAME, None).await }))
            .await
            .unwrap();
        // A second run has nothing else to do.
        let report = source.run().await;
        assert_eq!(report.applied.changed(), 0, "{report}");
        assert_eq!(licenses.url(GAME).await.unwrap(), license);
        assert_eq!(source.notices().await, Vec::<String>::new());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edited_game_is_taken_over_only_when_the_setting_says_so() {
    with_each_backend(|db, _| async move {
        let mut edited = released();
        edited["resources"][2]["items"][2]["value"] = json!("edited");
        let source = source(&db, &edited).await;
        let host = source.world.entities.host_own.clone();
        let server = insert_server(&db, &host, &plain(), None).await;
        source.publish("github", &Publish::new(1));
        let before = default_of(&db).await;
        let report = source.run().await;
        assert_eq!(
            (report.applied.linked, report.applied.left),
            (0, 1),
            "{report}"
        );
        assert_eq!(default_of(&db).await, before);
        assert!(!manager(&db).await.is_linked());

        source.set("catalog.overwrite_edited", json!(true)).await;
        let report = source.run().await;
        assert_eq!(report.applied.linked, 1, "{report}");
        // The edit lives on in a shared profile of the server.
        assert!(server_row(&db, &server).await.shared_profile_id.is_some());
        assert_eq!(
            message(&source.world, &server).await,
            ("edited".to_owned(), "shared_profile".to_owned())
        );

        // Somebody who unlinks a game means it.
        let (status, _) = admin(&source.world)(Method::DELETE, LINK, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let report = source.run().await;
        assert_eq!(
            (report.applied.linked, report.applied.left),
            (0, 1),
            "{report}"
        );
        assert!(!manager(&db).await.is_linked());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_take_over_lists_what_could_not_be_moved() {
    with_each_backend(|db, _| async move {
        let mut edited = released();
        edited["ports"]["ports"][1]["protocol"] = json!("udp");
        let source = source(&db, &edited).await;
        source.publish("github", &Publish::new(1));
        source.set("catalog.overwrite_edited", json!(true)).await;
        let report = source.run().await;
        assert_eq!(report.applied.linked, 1, "{report}");

        let events = source.world.app.audit.events();
        let event = events
            .iter()
            .find(|e| e.action == "game.catalog_link")
            .unwrap();
        assert!(event.summary.contains("are lost"), "{}", event.summary);
        assert_eq!(
            event.changes,
            Some(json!({ "ports": { "after": "the ports of the game apply" } }))
        );
        let lost = "Local changes of a game were lost";
        assert_eq!(source.notices().await, [lost]);
        // Told once: the next run has nothing to do.
        source.run().await;
        assert_eq!(source.notices().await, [lost]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_lost_of_a_game_that_nobody_edited() {
    with_each_backend(|db, _| async move {
        let source = source(&db, &released()).await;
        // Exactly what the release added, while the entry has another check and other systems.
        let was = document(RELEASED)["version_check"].clone();
        let row = gw_db::repo::game_files::VersionCheckRow {
            game_id: GAME.to_owned(),
            enabled: true,
            auto_fetch: true,
            config_json: was["config"].to_string(),
            allowed_download_hosts: was["allowed_download_hosts"].to_string(),
            configured_by: None,
            updated_at: "2026-01-01T00:00:00.000Z".into(),
            last_checked_at: None,
            last_error: String::new(),
        };
        let files = SqlGameFileRepo::new(db.clone());
        db.tx(move |tx| Box::pin(async move { files.put_check_in(tx, &row).await }))
            .await
            .unwrap();
        source.publish(
            "github",
            &changed(1, |e| {
                e["version_check"]["config"]["version_selector"] = json!("$.latest.snapshot");
            }),
        );
        // A preview does not know who asks, and still finds what an earlier release added.
        let (status, seen) = admin(&source.world)(Method::GET, PREVIEW, None).await;
        assert_eq!(status, StatusCode::OK, "{seen}");
        assert_eq!(seen["not_moved"], json!([]), "{seen}");
        let report = source.run().await;
        assert_eq!(report.applied.linked, 1, "{report}");
        assert_eq!(source.notices().await, Vec::<String>::new());
        let events = source.world.app.audit.events();
        let mut links = events.iter().filter(|e| e.action == "game.catalog_link");
        let event = links.next().unwrap();
        assert!(!event.summary.contains("lost"), "{}", event.summary);
        assert_eq!(event.changes, None);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_reaches_only_what_no_layer_sets() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let host = source.world.entities.host_own.clone();
        let shared = insert_profile(&db, &profile_row("shared", &motd("shared"))).await;
        let own = insert_server(&db, &host, &motd("own"), Some(&shared)).await;
        let inherits = insert_server(&db, &host, &plain(), Some(&shared)).await;
        let neither = insert_server(&db, &host, &plain(), None).await;
        source.publish(
            "github",
            &changed(2, |e| {
                e["definition"]["resources"][2]["items"][2]["value"] = json!("catalog");
                e["game"]["description"] = json!("New text");
                e["game"]["name"] = json!("New name");
            }),
        );
        let report = source.run().await;
        assert_eq!(report.applied.updated, 1, "{report}");
        for (server, value, layer) in [
            (&own, "own", "server_override"),
            (&inherits, "shared", "shared_profile"),
            (&neither, "catalog", "game_default"),
        ] {
            assert_eq!(
                message(&source.world, server).await,
                (value.to_owned(), layer.to_owned())
            );
        }
        let game = SqlGameRepo::new(db.clone()).get(GAME).await.unwrap();
        assert_eq!(
            (&*game.name, &*game.description),
            ("Block Game", "New text")
        );
    })
    .await;
}

/// The own profile of a server that only `eula.txt` as plain text allows.
fn eula_text() -> Value {
    json!({ "schema_version": 1, "resources": [{
        "key": "eula", "items": [{ "path": "content", "value": "eula=true" }]
    }] })
}

fn eula_as_ini(entry: &mut Value) {
    let eula = &mut entry["definition"]["resources"][1];
    eula["content"] = json!("ini");
    eula["items"] = json!([{ "key": "eula", "value": "{{gw.eula_accepted}}" }]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_that_would_break_a_server_waits_and_is_told_once() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let world = &source.world;
        let host = world.entities.host_own.clone();
        let breaks = insert_server(&db, &host, &eula_text(), None).await;
        insert_server(&db, &host, &plain(), None).await;
        let before = default_of(&db).await;
        source.publish(
            "github",
            &changed(2, |entry| {
                eula_as_ini(entry);
                entry["eula"]["url"] = json!("https://example.com/new-license");
            }),
        );
        for _ in 0..3 {
            let report = source.run().await;
            assert_eq!((report.applied.updated, report.applied.held.len()), (0, 1));
            assert_eq!(report.applied.held[0].reason, HeldReason::NewIssues);
        }
        assert_eq!(default_of(&db).await, before, "the old entry stays whole");
        let license = SqlGameLicenseRepo::new(db.clone()).url(GAME).await.unwrap();
        assert_eq!(license.as_deref(), Some("https://example.com/new-license"));
        assert_eq!(effective(world, &breaks).await["issues"], json!([]));
        assert_eq!(
            source.notices().await,
            ["A catalog update was not applied"],
            "one notice for three runs"
        );

        let (status, waiting) = admin(world)(Method::GET, UPDATES, None).await;
        assert_eq!(status, StatusCode::OK, "{waiting}");
        assert_eq!(waiting[0]["game_id"], GAME);
        assert_eq!(waiting[0]["reason"], "new_issues");
        assert_eq!(waiting[0]["details"].as_array().unwrap().len(), 1);
        assert_eq!(waiting[0]["details"][0]["server_id"], json!(breaks));
        // It cannot be accepted, only fixed.
        let accept = json!({ "digest": waiting[0]["digest"] });
        let (status, refused) = admin(world)(Method::POST, UPDATE, Some(accept)).await;
        assert_eq!(
            (status, &refused["code"]),
            (StatusCode::CONFLICT, &json!("catalog_update_held")),
            "{refused}"
        );

        let path = format!("/api/v1/servers/{breaks}");
        let fix = json!({ "expected_version": 1, "override": plain() });
        let (status, body) = admin(world)(Method::PATCH, &path, Some(fix)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let report = source.run().await;
        assert_eq!((report.applied.updated, report.applied.held.len()), (1, 0));
        let (_, waiting) = admin(world)(Method::GET, UPDATES, None).await;
        assert_eq!(waiting, json!([]));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_that_moves_files_waits_until_somebody_accepts_it() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let world = &source.world;
        let host = world.entities.host_own.clone();
        let server = insert_server(&db, &host, &plain(), None).await;
        let moves = |world: &'static str| {
            move |entry: &mut Value| {
                for path in ["path_linux", "path_windows"] {
                    entry["definition"]["resources"][4][path] = json!(world);
                    entry["definition"]["resources"][5][path] = json!(world);
                }
            }
        };
        source.publish("github", &changed(2, moves("data/world")));
        let report = source.run().await;
        assert_eq!(report.applied.held[0].reason, HeldReason::PathsChanged);
        let digest = report.applied.held[0].digest.clone();
        let old = json!({ "digest": "0".repeat(64) });
        let (status, _) = admin(world)(Method::POST, UPDATE, Some(old)).await;
        assert_eq!(status, StatusCode::CONFLICT, "another version of the entry");
        assert_eq!(
            effective(world, &server).await["resolved"]["resources"][4]["path_linux"],
            "world"
        );

        let accept = json!({ "digest": digest });
        let (status, body) = admin(world)(Method::POST, UPDATE, Some(accept)).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(
            effective(world, &server).await["resolved"]["resources"][4]["path_linux"],
            "data/world"
        );
        let report = source.run().await;
        assert_eq!(
            (report.applied.changed(), report.applied.held.len()),
            (0, 0)
        );

        // The next one that moves files asks again.
        source.publish("github", &changed(3, moves("other/world")));
        assert_eq!(source.run().await.applied.held.len(), 1);
        assert_eq!(source.notices().await.len(), 2);
    })
    .await;
}

/// A game may look for its saves from another folder, or not read the ones it has.
#[tokio::test(flavor = "multi_thread")]
async fn another_working_folder_or_steam_branch_waits_until_somebody_accepts_it() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let world = &source.world;
        let host = world.entities.host_own.clone();
        insert_server(&db, &host, &plain(), None).await;
        let steam = source.catalog().await.get("valheim").unwrap().link_target();
        let steam = Links::new(&db, ProfileRules::with_limit(1024 * 1024))
            .add(&steam, None)
            .await
            .unwrap();
        let server = insert_server(&db, &host, &plain(), None).await;
        for (sqlite, postgres) in [
            (
                "UPDATE profiles SET game_id = ?1 WHERE id = (SELECT override_profile_id FROM \
                 game_servers WHERE id = ?2)",
                "UPDATE profiles SET game_id = $1 WHERE id = (SELECT override_profile_id FROM \
                 game_servers WHERE id = $2)",
            ),
            (
                "UPDATE game_servers SET game_id = ?1 WHERE id = ?2",
                "UPDATE game_servers SET game_id = $1 WHERE id = $2",
            ),
        ] {
            crate::woven_support::exec(&db, sqlite, postgres, &steam.id, &server).await;
        }

        let publish = |sequence, folder: Value, branch: Value| {
            changed(sequence, |e| {
                e["definition"]["launch"][0]["working_dir"] = folder;
            })
            .edit("valheim", |e| e["definition"]["steam_branch"] = branch)
        };
        let evrima = json!({ "linux": "evrima" });
        source.publish("github", &publish(2, json!("run"), evrima.clone()));
        let report = source.run().await;
        assert_eq!(report.applied.held.len(), 2, "{report}");
        for (game, said) in [
            (
                GAME,
                "`server` starts in on Linux: the server folder is now run",
            ),
            (
                steam.id.as_str(),
                "Steam branch on Linux: public is now evrima",
            ),
        ] {
            let held = report.applied.held.iter().find(|h| h.game_id == game);
            let held = held.expect("the update waits");
            assert_eq!(held.reason, HeldReason::PathsChanged);
            let problems = &held.details[0].problems;
            assert!(problems.iter().any(|p| p.contains(said)), "{problems:?}");
            let accept = json!({ "digest": held.digest });
            let path = format!("/api/v1/games/{game}/catalog-update");
            let (status, body) = admin(world)(Method::POST, &path, Some(accept)).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        }

        // The way back asks as well, and an entry that leaves both alone does not.
        source.publish(
            "github",
            &publish(3, json!("run"), evrima).edit(ENTRY, |e| {
                e["definition"]["stop"]["command"] = json!("end");
            }),
        );
        let report = source.run().await;
        assert_eq!(
            (report.applied.updated, report.applied.held.len()),
            (1, 0),
            "{report}"
        );
        source.publish("github", &publish(4, json!(null), json!(null)));
        assert_eq!(source.run().await.applied.held.len(), 2);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn servers_get_the_ports_an_update_adds_or_it_waits() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let world = &source.world;
        let host = world.entities.host_own.clone();
        let ranges = async |text: &str| {
            let path = format!("/api/v1/hosts/{host}");
            let body = json!({ "port_ranges": text });
            let (status, body) = admin(world)(Method::PATCH, &path, Some(body)).await;
            assert_eq!(status, StatusCode::OK, "{body}");
        };
        ranges("27015").await;
        let one = insert_server(&db, &host, &plain(), None).await;
        let two = insert_server(&db, &host, &plain(), None).await;
        source.publish(
            "github",
            &changed(2, |e| {
                let ports = &mut e["definition"]["ports"]["ports"];
                ports
                    .as_array_mut()
                    .unwrap()
                    .push(json!({ "role": "query", "protocol": "udp" }));
            }),
        );
        let report = source.run().await;
        assert_eq!(report.applied.held[0].reason, HeldReason::MissingPorts);
        assert_eq!(report.applied.held[0].details.len(), 1);
        for id in [&one, &two] {
            assert_eq!(server_row(&db, id).await.query_port, None, "all or none");
        }

        ranges("27015-27016").await;
        let report = source.run().await;
        assert_eq!(report.applied.updated, 1, "{report}");
        let mut ports = Vec::new();
        for id in [&one, &two] {
            ports.push(server_row(&db, id).await.query_port);
        }
        ports.sort_unstable();
        assert_eq!(ports, [Some(27_015), Some(27_016)]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_port_that_needs_another_transport_gets_it_or_the_update_waits() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let host = source.world.entities.host_own.clone();
        let one = insert_server(&db, &host, &plain(), None).await;
        let two = insert_server(&db, &host, &plain(), None).await;
        let ports = SqlPortAllocationRepo::new(db.clone());
        let row = |server: &str, protocol: &str, role: &str| PortAllocation {
            host_id: host.clone(),
            port: 25_565,
            protocol: protocol.to_owned(),
            server_id: server.to_owned(),
            role: role.to_owned(),
        };
        let theirs = row(&two, "udp", "query");
        let (write, game, other) = (ports.clone(), row(&one, "tcp", "game"), theirs.clone());
        db.tx(move |tx| {
            Box::pin(async move {
                assert!(write.insert_in(tx, &game).await?);
                assert!(write.insert_in(tx, &other).await?);
                let at = gw_db::repo::game_servers::Ports {
                    game: Some(25_565),
                    ..Default::default()
                };
                write.assign_in(tx, &game.server_id, at).await
            })
        })
        .await
        .unwrap();
        let held = async || {
            let rows = ports.for_server(&one).await.unwrap();
            rows.into_iter()
                .map(|r| format!("{} {}/{}", r.role, r.port, r.protocol))
                .collect::<Vec<_>>()
        };
        let speaks = |protocol: &'static str| {
            move |e: &mut Value| e["definition"]["ports"]["ports"][0]["protocol"] = json!(protocol)
        };

        source.publish("github", &changed(2, speaks("both")));
        let report = source.run().await;
        assert_eq!(report.applied.updated, 0, "another server has it: {report}");
        assert_eq!(report.applied.held[0].reason, HeldReason::MissingPorts);
        let details = &report.applied.held[0].details;
        assert_eq!(details.len(), 1, "{details:?}");
        assert_eq!(details[0].server_id.as_ref(), Some(&one));
        assert_eq!(held().await, ["game 25565/tcp"]);

        let release = ports.clone();
        db.tx(move |tx| Box::pin(async move { release.release_in(tx, &theirs).await }))
            .await
            .unwrap();
        let report = source.run().await;
        assert_eq!(report.applied.updated, 1, "{report}");
        assert_eq!(held().await, ["game 25565/tcp", "game 25565/udp"]);
        assert_eq!(server_row(&db, &one).await.game_port, Some(25_565));

        // What it does not use any more is free for others.
        source.publish("github", &changed(3, speaks("udp")));
        assert_eq!(source.run().await.applied.updated, 1);
        assert_eq!(held().await, ["game 25565/udp"]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_that_cannot_be_updated_does_not_hold_the_others_back() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let host = source.world.entities.host_own.clone();
        insert_server(&db, &host, &plain(), None).await;
        let entry = source.catalog().await.get("valheim").unwrap().link_target();
        let other = Links::new(&db, ProfileRules::with_limit(1024 * 1024))
            .add(&entry, None)
            .await
            .unwrap();
        // The update of the first game waits, and admins know.
        let moves = |entry: &mut Value| {
            for path in ["path_linux", "path_windows"] {
                entry["definition"]["resources"][4][path] = json!("data/world");
            }
        };
        source.publish("github", &changed(2, moves));
        assert_eq!(source.run().await.applied.held.len(), 1);

        source
            .sql("UPDATE profiles SET definition_json = 'x' || definition_json WHERE kind = 'default' AND game_id = '00000000-0000-7000-8000-0000000000e1'")
            .await;
        let next = changed(3, moves).edit("valheim", |e| e["game"]["genres"] = json!(["Survival"]));
        source.publish("github", &next);
        let reason = source.fails().await;
        assert!(reason.contains("Block Game"), "{reason}");
        let catalog = source.catalog().await;
        let records = SqlCatalogRepo::new(db.clone());
        let row = records.game(&other.id).await.unwrap().unwrap();
        assert_eq!(row.applied_digest, catalog.get("valheim").unwrap().digest());
        let state = SyncState::load(&db).await.unwrap();
        assert_eq!(state.sites[&Site::Github].sequence, 3, "the run is stored");
        assert!(state.message.contains("Block Game"), "{}", state.message);
        let row = records.game(GAME).await.unwrap().unwrap();
        assert!(!row.held_digest.is_empty(), "it still waits");

        source
            .sql("UPDATE profiles SET definition_json = substr(definition_json, 2) WHERE kind = 'default' AND game_id = '00000000-0000-7000-8000-0000000000e1'")
            .await;
        let report = source.run().await;
        assert_eq!(report.applied.held.len(), 1, "{report}");
        assert_eq!(source.notices().await.len(), 1, "told once");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_canceled_run_leaves_the_games_it_did_not_reach_as_they_are() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let host = source.world.entities.host_own.clone();
        insert_server(&db, &host, &plain(), None).await;
        let moves = |entry: &mut Value| {
            for path in ["path_linux", "path_windows"] {
                entry["definition"]["resources"][4][path] = json!("data/world");
            }
        };
        source.publish("github", &changed(2, moves));
        assert_eq!(source.run().await.applied.held.len(), 1);
        let before = SyncState::load(&db).await.unwrap();

        let canceled = CancellationToken::new();
        canceled.cancel();
        let progress = Progress::detached();
        source.publish("github", &Publish::new(3));
        let sync = source.sync().for_run(&progress, &canceled);
        sync.run().await.unwrap_err();
        let state = SyncState::load(&db).await.unwrap();
        assert_eq!(
            (state.status, &state.message),
            (before.status, &before.message)
        );
        assert_eq!(state.sites[&Site::Github].sequence, 2);

        let app = &source.world.app.state;
        let applied = Applier::new(&db, app.settings.as_deref(), &app.auth)
            .unwrap()
            .for_run(&progress, &canceled)
            .run(&*source.catalog().await)
            .await
            .unwrap();
        assert!(applied.stopped && applied.held.is_empty(), "{applied:?}");
        let records = SqlCatalogRepo::new(db.clone());
        let row = records.game(GAME).await.unwrap().unwrap();
        assert!(!row.held_digest.is_empty(), "it still waits");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_breaks_off_keeps_what_it_learned() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        source.publish("github", &Publish::new(2));
        source
            .sql("ALTER TABLE game_catalog RENAME TO game_catalog_away")
            .await;
        source.fails().await;
        let state = SyncState::load(&db).await.unwrap();
        assert_eq!(state.status, Status::Failed);
        assert_eq!(state.sites[&Site::Github].sequence, 2);
        source
            .sql("ALTER TABLE game_catalog_away RENAME TO game_catalog")
            .await;
        assert_eq!(source.run().await.status, Status::Current);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_unlinked_during_a_run_is_not_linked_by_it() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let state = &source.world.app.state;
        let applier = Applier::new(&db, state.settings.as_deref(), &state.auth).unwrap();
        // The run saw the game before an admin linked and unlinked it.
        let game = SqlGameRepo::new(db.clone()).get(GAME).await.unwrap();
        let links = Links::new(&db, ProfileRules::with_limit(1024 * 1024));
        links.unlink(GAME).await.unwrap();
        let entry = source.catalog().await.get(ENTRY).unwrap().link_target();
        let link = async |unasked| {
            let cause = Cause::Link {
                owner: None,
                unasked,
                edited: true,
            };
            applier.attempt(&game, &entry, cause, None, false).await
        };
        let refused = link(true).await;
        assert!(matches!(refused, Err(ApiError::Conflict(_))), "{refused:?}");
        assert!(!manager(&db).await.is_linked());
        assert!(matches!(link(false).await, Ok(Attempt::Done(_))));
        assert!(manager(&db).await.is_linked());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_of_the_upstream_is_not_touched_and_both_jobs_go_side_by_side() {
    use gw_server::catalog::export::{Importer, RawBundle};
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let bundle = |name: &str| {
            json!({ "format": "gameweaver-catalog", "schema_version": 1,
                "generated_at": "2020-01-01T00:00:00.000Z", "source_instance": "test", "games": [
                { "slug": "valheim", "name": name, "source_kind": "steam", "steam_app_id": 892_970,
                  "steam_server_app_id": 896_660, "metadata": { "supports_linux": true },
                  "default_profile": { "schema_version": 1 } },
                { "slug": ENTRY, "name": "Taken", "source_kind": "manual",
                  "metadata": { "supports_linux": true },
                  "default_profile": { "schema_version": 1 } }
            ] })
        };
        let import = async |name: &str| {
            let bundle = RawBundle::parse(bundle(name).to_string().as_bytes(), 1 << 20).unwrap();
            Importer::from_settings(db.clone(), None, false)
                .upstream()
                .import(bundle, false)
                .await
                .unwrap()
        };
        let report = import("Theirs").await;
        assert_eq!(
            (report.new.len(), report.rejected.len()),
            (1, 1),
            "{report:?}"
        );
        let games = SqlGameRepo::new(db.clone());
        let theirs = async || {
            let all = games.linked().await.unwrap();
            all.into_iter()
                .find(|(_, m)| m.managed_by == MANAGED_UPSTREAM)
                .unwrap()
                .0
        };
        let id = theirs().await;
        // An untouched, empty game with an entry is not linked while the upstream manages it.
        source.publish(
            "github",
            &changed(2, |e| e["game"]["genres"] = json!(["Sandbox"])),
        );
        let report = source.run().await;
        assert_eq!(
            (report.applied.linked, report.applied.updated),
            (0, 1),
            "{report}"
        );
        assert_eq!(theirs().await, id);
        assert_eq!(import("Newer").await.updated.len(), 1);
        assert_eq!(games.get(&id).await.unwrap().name, "Newer");
        assert_eq!(games.get(GAME).await.unwrap().name, "Block Game");
    })
    .await;
}

/// A host whose Woven takes a whole profile with a start, or an older one.
pub(crate) struct Host {
    pub(crate) woven: FakeWoven,
    handle: gw_server::woven::listener::ListenerHandle,
    pub(crate) id: String,
    /// Generation of the newest desired state heard.
    newest: u64,
}

impl Host {
    pub(crate) async fn connect(world: &World, version: &str, whole: bool) -> Self {
        let (port, handle) = serve(world).await;
        let identity = Identity::enroll(world, 44).await;
        let mut greeting = hello(version);
        if whole {
            greeting
                .capabilities
                .push(capability::START_PROFILE.to_owned());
        }
        let woven = FakeWoven::connect(port, &identity, greeting).await;
        let id = identity.host_id.clone();
        for _ in 0..200 {
            use gw_db::repo::hosts::{HostRepo, HostTelemetryRepo, SqlHostRepo};
            let repo = SqlHostRepo::new(world.db().clone());
            if repo.get(&id).await.unwrap().woven_version == version
                && (!whole || repo.telemetry(&id).await.unwrap().capabilities != "[]")
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        Self {
            woven,
            handle,
            id,
            newest: 0,
        }
    }

    pub(crate) async fn close(self, world: &World) {
        self.woven.close().await;
        stop(world, self.handle).await;
    }

    /// The next start and what was sent before it.
    pub(crate) async fn start(
        &mut self,
        world: &World,
        server: &str,
    ) -> (Vec<CommandKind>, CommandKind) {
        let path = format!("/api/v1/servers/{server}/start");
        let (status, body) = admin(world)(Method::POST, &path, None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let mut before = Vec::new();
        loop {
            let command = self.woven.command().await;
            let id = command.command_id;
            match &command.kind {
                CommandKind::DesiredStateSync { .. } => finish(&mut self.woven, id).await,
                CommandKind::ServerStart { profile, .. } => {
                    self.woven.ack(id).await;
                    let data = profile.is_some().then_some(ResultData::ProfileHeld);
                    let result = CommandResult {
                        command_id: id,
                        outcome: Outcome::Succeeded,
                        data,
                    };
                    self.woven.send(Body::Result(result)).await;
                    return (before, command.kind);
                }
                _ => {
                    finish(&mut self.woven, id).await;
                    before.push(command.kind);
                }
            }
        }
    }
}

impl Host {
    pub(crate) async fn act(&self, world: &World, server: &str, action: &str) {
        let path = format!("/api/v1/servers/{server}/{action}");
        let (status, body) = admin(world)(Method::POST, &path, None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{action}: {body}");
    }

    /// Go through what the host gets, with every sync answered at once, until `done` is content
    /// with the newest desired state and the commands that wait for an answer. Like Woven, it
    /// ignores a state older than one it has.
    async fn heard(
        &mut self,
        done: impl Fn(Option<&DesiredServer>, &[(Uuid, CommandKind)]) -> bool,
    ) -> (DesiredServer, Vec<(Uuid, CommandKind)>) {
        let (mut desired, mut open) = (None, Vec::new());
        while !done(desired.as_ref(), &open) {
            let command = self.woven.command().await;
            if let CommandKind::DesiredStateSync {
                servers,
                generation,
            } = command.kind
            {
                finish(&mut self.woven, command.command_id).await;
                if generation > self.newest {
                    self.newest = generation;
                    desired = servers.into_iter().next();
                }
            } else {
                self.woven.ack(command.command_id).await;
                open.push((command.command_id, command.kind));
            }
        }
        (desired.unwrap(), open)
    }
}

const fn settled(desired: Option<&DesiredServer>) -> bool {
    matches!(
        desired,
        Some(DesiredServer {
            start_pending: false,
            start_command: None,
            ..
        })
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn the_desired_state_names_a_start_with_a_profile_until_it_has_ended() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let world = &source.world;
        let mut host = Host::connect(world, "0.3.0", true).await;
        let server = insert_server(&db, &host.id, &plain(), None).await;
        host.act(world, &server, "start").await;
        let (desired, open) = host
            .heard(|desired, open| desired.is_some_and(|d| d.start_pending) && !open.is_empty())
            .await;
        let (start, kind) = &open[0];
        assert!(profile_in(kind).is_some());
        assert!(desired.running && desired.start_pending, "{desired:?}");
        assert_eq!(desired.start_command, Some(*start));

        // The start fails, so the host must not wait for it any longer.
        let failed = Outcome::Failed {
            code: "profile_not_applied".into(),
            message: "no".into(),
        };
        host.woven.result(*start, failed).await;
        let (desired, _) = host.heard(|desired, _| settled(desired)).await;
        assert!(desired.running);

        host.start(world, &server).await;
        wait_until_current(world, &server).await;
        let states = world.app.state.woven.as_ref().unwrap().desired_states();
        states.changed(&host.id).await.unwrap();
        host.heard(|desired, _| settled(desired)).await;
        host.close(world).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_behind_which_an_update_waits_is_not_waited_for_once_it_is_canceled() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let world = &source.world;
        let mut host = Host::connect(world, "0.3.0", true).await;
        let server = insert_server(&db, &host.id, &plain(), None).await;
        let post = async |path: String, body: Option<Value>| {
            let (status, body) = admin(world)(Method::POST, &path, body).await;
            assert!(status.is_success(), "{path}: {status} {body}");
            body
        };
        // The backup goes on, so the start stays in the queue.
        let path = format!("/api/v1/servers/{server}/backups");
        post(path, Some(json!({}))).await;
        loop {
            let command = host.woven.command().await;
            if matches!(command.kind, CommandKind::BackupCreate { .. }) {
                host.woven.ack(command.command_id).await;
                break;
            }
            finish(&mut host.woven, command.command_id).await;
        }
        let start = post(format!("/api/v1/servers/{server}/start"), None).await;
        host.heard(|desired, _| desired.is_some_and(|d| d.start_pending))
            .await;
        host.act(world, &server, "update").await;
        let id = start["activity_id"].as_str().unwrap();
        post(format!("/api/v1/activity/{id}/cancel"), None).await;
        host.heard(|desired, _| settled(desired)).await;
        host.close(world).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_of_a_running_server_names_the_start_that_follows_it() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let world = &source.world;
        let mut host = Host::connect(world, "0.3.0", true).await;
        let server = insert_server(&db, &host.id, &plain(), None).await;
        host.start(world, &server).await;
        wait_until_current(world, &server).await;
        source.publish("github", &changed(2, other_process));
        assert_eq!(source.run().await.applied.updated, 1);

        host.act(world, &server, "update").await;
        let (desired, open) = host
            .heard(|desired, open| {
                // A sync written before the first start ended still names that one.
                let named = desired.and_then(|d| d.start_command);
                open.iter().any(|(id, kind)| {
                    matches!(kind, CommandKind::ServerUpdate { .. }) && named > Some(*id)
                })
            })
            .await;
        assert!(desired.running);
        let update = open.last().unwrap().0;
        host.woven.result(update, Outcome::Succeeded).await;
        let start = loop {
            let command = host.woven.command().await;
            if matches!(command.kind, CommandKind::ServerStart { .. }) {
                break command;
            }
            finish(&mut host.woven, command.command_id).await;
        };
        assert_eq!(desired.start_command, Some(start.command_id));
        assert!(profile_in(&start.kind).is_some());
        // Somebody asked for the update, not for a new world.
        assert!(matches!(
            start.kind,
            CommandKind::ServerStart {
                first_start: false,
                ..
            }
        ));
        host.close(world).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_on_an_older_woven_is_not_announced() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let world = &source.world;
        let mut host = Host::connect(world, "0.2.0", false).await;
        let server = insert_server(&db, &host.id, &plain(), None).await;
        host.act(world, &server, "start").await;
        let (desired, _) = host
            .heard(|desired, _| desired.is_some_and(|d| d.running))
            .await;
        assert!(settled(Some(&desired)), "{desired:?}");
        host.close(world).await;
    })
    .await;
}

pub(crate) fn profile_in(kind: &CommandKind) -> Option<&StartProfile> {
    match kind {
        CommandKind::ServerStart { profile, .. } => profile.as_deref(),
        _ => None,
    }
}

/// The entry with another way to start and stop, and a file that goes with it.
fn other_process(entry: &mut Value) {
    entry["definition"]["launch"][0]["args"] = json!(["--nogui", "--world-dir", "."]);
    entry["definition"]["stop"]["command"] = json!("end");
    entry["definition"]["resources"][2]["items"][2]["value"] = json!("catalog");
}

/// Wait until the host has the current profile and the server knows how the command that brought it
/// ended. A server whose profile did not change is current before.
pub(crate) async fn wait_until_current(world: &World, server: &str) {
    let servers = SqlGameServerRepo::new(world.db().clone());
    for _ in 0..200 {
        let config = effective(world, server).await;
        let known = servers.host_profile(server).await.unwrap();
        if config["update_needed"] == false
            && config["applies_at_start"] == false
            && known.sent_profile_command_id.is_none()
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }
    panic!("the host never got the current profile");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_brings_a_changed_launch_and_stop_with_the_files() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let world = &source.world;
        let mut host = Host::connect(world, "0.3.0", true).await;
        let server = insert_server(&db, &host.id, &plain(), None).await;
        source.publish("github", &changed(2, other_process));
        assert_eq!(source.run().await.applied.updated, 1);
        let config = effective(world, &server).await;
        assert_eq!(config["update_needed"], false, "{config}");
        assert_eq!(config["applies_at_start"], true, "{config}");

        let (before, start) = host.start(world, &server).await;
        assert!(
            before.is_empty(),
            "nothing goes ahead of the start: {before:?}"
        );
        let profile = profile_in(&start).expect("the whole profile");
        assert_eq!(
            profile.definition["launch"][0]["args"],
            json!(["--nogui", "--world-dir", "."])
        );
        assert_eq!(profile.definition["stop"]["command"], "end");
        assert!(
            serde_json::to_string(&profile.files)
                .unwrap()
                .contains("catalog")
        );
        wait_until_current(world, &server).await;
        host.close(world).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_woven_gets_no_part_of_a_changed_process() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let world = &source.world;
        let mut host = Host::connect(world, "0.2.0", false).await;
        let server = insert_server(&db, &host.id, &plain(), None).await;
        source.publish("github", &changed(2, other_process));
        assert_eq!(source.run().await.applied.updated, 1);
        let config = effective(world, &server).await;
        assert_eq!(config["update_needed"], true, "{config}");
        assert_eq!(config["applies_at_start"], false, "{config}");

        // It starts with what it has: neither the file nor the arguments.
        let (before, start) = host.start(world, &server).await;
        assert_eq!(before, [], "no file of the new profile");
        assert!(profile_in(&start).is_none());

        // An update brings the definition whole, and the next start the files.
        let act = async |action: &str| {
            let path = format!("/api/v1/servers/{server}/{action}");
            let (status, body) = admin(world)(Method::POST, &path, None).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{action}: {body}");
        };
        act("stop").await;
        until(&mut host.woven, |k| {
            matches!(k, CommandKind::ServerStop { .. })
        })
        .await;
        act("update").await;
        let sent = until(&mut host.woven, |k| {
            matches!(k, CommandKind::ServerUpdate { .. })
        })
        .await;
        let text = serde_json::to_string(&sent.last().unwrap().kind).unwrap();
        assert!(text.contains("--world-dir"), "{text}");
        wait_until_current(world, &server).await;
        host.close(world).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_entry_for_a_newer_woven_is_not_installed_on_an_older_one() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let world = &source.world;
        let host = Host::connect(world, "0.2.0", false).await;
        let server = insert_server(&db, &host.id, &plain(), None).await;
        let publish = changed(2, other_process);
        let mut index = publish.index();
        index.games[0].min_woven_version = "0.4.0".to_owned();
        let files = publish.with_index(&index, &source.current);
        source
            .forge
            .serve("github", crate::catalog_source::archive(&files));
        source.run().await;
        let row = SqlCatalogRepo::new(db.clone())
            .game(GAME)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.min_woven_version, "0.4.0");

        for action in ["update", "install"] {
            let path = format!("/api/v1/servers/{server}/{action}");
            let (status, body) = admin(world)(Method::POST, &path, None).await;
            assert_eq!(
                (status, &body["code"]),
                (StatusCode::CONFLICT, &json!("woven_too_old")),
                "{action}: {body}"
            );
        }
        let body = json!({ "name": "New", "host_id": host.id, "game_id": GAME,
            "eula_accepted": true, "max_players": 8, "memory_min_mb": 512, "memory_max_mb": 1024 });
        let (status, body) = admin(world)(Method::POST, "/api/v1/servers", Some(body)).await;
        assert_eq!(body["code"], "woven_too_old", "{status} {body}");
        host.close(world).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_server_is_neither_restarted_nor_sent_anything() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let world = &source.world;
        let mut host = Host::connect(world, "0.3.0", true).await;
        let server = insert_server(&db, &host.id, &plain(), None).await;
        host.start(world, &server).await;
        wait_until_current(world, &server).await;
        let commands = async || {
            SqlCommandRepo::new(db.clone())
                .list(&CommandFilter {
                    visibility: CommandVisibility {
                        all_server_commands: true,
                        hide_private_servers: false,
                        servers: Vec::new(),
                        server_hosts: Vec::new(),
                        all_host_commands: true,
                        hosts: Vec::new(),
                    },
                    server_id: Some(server.clone()),
                    host_id: None,
                    states: Vec::new(),
                    since: None,
                    kind: None,
                    exclude_kinds: Vec::new(),
                    q: None,
                    sort: CommandSort::Created,
                    descending: false,
                    offset: 0,
                    limit: 100,
                })
                .await
                .unwrap()
                .0
                .len()
        };
        let (count, before) = (commands().await, server_row(&db, &server).await);
        assert_eq!(before.desired_state, "running");
        source.publish("github", &changed(2, other_process));
        assert_eq!(source.run().await.applied.updated, 1);
        assert_eq!(commands().await, count);
        let after = server_row(&db, &server).await;
        assert_eq!(after.desired_state, before.desired_state);
        assert_eq!(after.version, before.version);
        // Neither does the host get it with its desired state.
        while let Some(command) = host
            .woven
            .command_within(std::time::Duration::from_millis(400))
            .await
        {
            assert!(
                matches!(command.kind, CommandKind::DesiredStateSync { .. }),
                "{command:?}"
            );
            assert!(
                !serde_json::to_string(&command.kind)
                    .unwrap()
                    .contains("--world-dir")
            );
        }
        assert_eq!(effective(world, &server).await["applies_at_start"], true);
        host.close(world).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upgrade_without_a_network_brings_its_built_in_entries() {
    with_each_backend(|db, _| async move {
        let mut source = linked(&db).await;
        for name in ["github", "gitlab"] {
            source.forge.fail(name, 503);
        }
        let mut entry = document(MINECRAFT);
        other_process(&mut entry);
        source.restart(built_in(9, &[entry]));
        source.fails().await;
        let default = document(&default_of(&db).await.definition_json);
        assert_eq!(default["stop"]["command"], "end");
        // An older one would take something back, so the accepted publish stands.
        source.restart(built_in(0, &[document(MINECRAFT)]));
        std::fs::remove_dir_all(source.world.app.dir.path().join("catalog")).unwrap();
        source.fails().await;
        let default = document(&default_of(&db).await.definition_json);
        assert_eq!(default["stop"]["command"], "end");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn updates_name_only_the_servers_the_caller_can_see() {
    with_each_backend(|db, _| async move {
        let mut source = linked(&db).await;
        let host = source.world.entities.host_own.clone();
        insert_server(&db, &host, &eula_text(), None).await;
        let verb = gw_server::rbac::catalog::Verb::GameManage;
        source.world.add_user("curator", &[], &[verb]).await;
        source.publish("github", &changed(2, eula_as_ini));
        source.run().await;
        let who = Who::Named("curator");
        let (status, seen) = send(&source.world, who, Method::GET, UPDATES, None).await;
        assert_eq!(status, StatusCode::OK, "{seen}");
        assert_eq!(seen[0]["details"], json!([]), "{seen}");
        assert_eq!(seen[0]["hidden_servers"], 1);
    })
    .await;
}

fn some_digest(_: &crate::authz::Ctx) -> Value {
    json!({ "digest": "0".repeat(64) })
}

#[tokio::test(flavor = "multi_thread")]
async fn catalog_routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let source = source(&db, &released()).await;
        let row = |method: Method, path: &'static str, who: Who, expect: StatusCode| -> Case {
            case(method, path, who, Relation::Own, expect)
        };
        let mut cases = Vec::new();
        for (who, status) in [
            (Who::Anonymous, StatusCode::UNAUTHORIZED),
            (Who::Disabled, StatusCode::UNAUTHORIZED),
            (Who::Unrelated, StatusCode::FORBIDDEN),
            (Who::Owner, StatusCode::FORBIDDEN),
            (Who::Operator, StatusCode::FORBIDDEN),
        ] {
            cases.push(row(Method::GET, STATUS, who, status));
            cases.push(row(Method::GET, UPDATES, who, status));
            cases.push(row(Method::POST, UPDATE, who, status).with_body(some_digest));
        }
        cases.push(row(Method::GET, STATUS, Who::Admin, StatusCode::OK));
        cases.push(row(Method::GET, UPDATES, Who::Admin, StatusCode::OK));
        // Nothing waits, and an unknown game is not there.
        cases.push(
            row(Method::POST, UPDATE, Who::Admin, StatusCode::CONFLICT).with_body(some_digest),
        );
        cases.push(
            case(
                Method::POST,
                "/api/v1/games/{server}/catalog-update",
                Who::Admin,
                Relation::Unknown,
                StatusCode::NOT_FOUND,
            )
            .with_body(some_digest),
        );
        authz_cases(&source.world, &cases).await;

        source.publish("github", &Publish::new(3));
        source.run().await;
        let (_, status) = admin(&source.world)(Method::GET, STATUS, None).await;
        assert_eq!(status["status"], "current", "{status}");
        assert_eq!(
            (&status["sequence"], &status["games"]),
            (&json!(3), &json!(2))
        );
        assert_eq!(status["used_site"], "github");
        assert_eq!(status["built_in"], false);
    })
    .await;
}
