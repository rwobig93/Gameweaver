//! What a host with an older Woven gets: nothing of a profile that needs a newer one, and no
//! launch value that would make it drop the whole message.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use axum::http::{Method, StatusCode};
use gw_protocol::command::{CommandKind, Sensitive};
use gw_protocol::launch::LaunchValue;
use gw_server::woven::commands::{CommandActor, NewCommand};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::catalog_updates::{Host, changed, effective, linked, plain, profile_in};
use crate::harness::with_each_backend;
use crate::profile_layers_api::{admin, insert_server, until};

fn file_only(entry: &mut Value) {
    entry["definition"]["resources"][2]["items"][2]["value"] = json!("catalog");
}

fn values_in(kind: &CommandKind) -> Option<Vec<&str>> {
    match kind {
        CommandKind::LaunchValuesSet { values, .. } => {
            Some(values.iter().map(|v| v.name.as_str()).collect())
        }
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn files_of_a_profile_for_a_newer_woven_wait_until_the_host_is_updated() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let world = &source.world;
        let mut host = Host::connect(world, "0.2.0", false).await;
        let server = insert_server(&db, &host.id, &plain(), None).await;
        let fresh = insert_server(&db, &host.id, &plain(), None).await;
        let (before, _) = host.start(world, &server).await;
        assert!(!before.is_empty(), "the first configuration");

        let publish = changed(2, file_only);
        let mut index = publish.index();
        index.games[0].min_woven_version = "0.4.0".to_owned();
        let files = publish.with_index(&index, &source.current);
        source
            .forge
            .serve("github", crate::catalog_source::archive(&files));
        assert_eq!(source.run().await.applied.updated, 1);
        let config = effective(world, &server).await;
        assert_eq!(config["update_needed"], true, "{config}");
        assert_eq!(config["applies_at_start"], false, "{config}");

        // It keeps what it has: the file waits, and so does what somebody changes now.
        let path = format!("/api/v1/servers/{server}");
        let (_, row) = admin(world)(Method::GET, &path, None).await;
        let body = json!({ "expected_version": row["version"], "max_players": 9 });
        let (status, body) = admin(world)(Method::PATCH, &path, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (before, start) = host.start(world, &server).await;
        assert_eq!(before, [], "nothing of the new profile");
        assert!(profile_in(&start).is_none());

        // One that never got a configuration has nothing to start with.
        let (sqlite, postgres) = (
            "UPDATE game_servers SET host_configured = 0 WHERE id = ?1 AND host_id = ?2",
            "UPDATE game_servers SET host_configured = FALSE WHERE id = $1 AND host_id = $2",
        );
        crate::woven_support::exec(&db, sqlite, postgres, &fresh, &host.id).await;
        let path = format!("/api/v1/servers/{fresh}/start");
        let (status, body) = admin(world)(Method::POST, &path, None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "woven_too_old", "{body}");
        host.close(world).await;
    })
    .await;
}

/// Woven before 0.3.0 drops a message with a name it does not know. The start behind it would
/// wait until the command expires.
async fn a_game_token_for(version: &'static str, knows: bool) {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let source = linked(&db).await;
            let world = &source.world;
            let mut host = Host::connect(world, version, false).await;
            let server = insert_server(&db, &host.id, &plain(), None).await;
            let publish = changed(2, |entry| {
                entry["definition"]["resources"][2]["items"][2]["value"] =
                    json!("{{gw.game_token}}");
                entry["definition"]["values"] = json!({ "game_token": {
                    "help": "Create one", "url": "https://example.com/tokens"
                } });
            });
            source.publish("github", &publish);
            assert_eq!(source.run().await.applied.updated, 1);
            let token = Uuid::new_v4().simple().to_string();
            let path = format!("/api/v1/servers/{server}/secrets/game_token");
            let body = json!({ "value": token });
            let (status, body) = admin(world)(Method::PUT, &path, Some(body)).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

            // The game takes none any more, and the server still has it.
            source.publish("github", &changed(3, file_only));
            assert_eq!(source.run().await.applied.updated, 1);
            let (before, _) = host.start(world, &server).await;
            let sent = before.iter().filter_map(values_in).next_back().unwrap();
            assert!(sent.contains(&"server_name"), "{sent:?}");
            assert_eq!(sent.contains(&"game_token"), knows, "{version}: {sent:?}");

            // Nor when it was queued before the host went back to an older version.
            let value = |name: &str| LaunchValue {
                name: name.to_owned(),
                value: Sensitive::new(token.clone()),
            };
            let kind = CommandKind::LaunchValuesSet {
                server_id: Uuid::parse_str(&server).unwrap(),
                values: vec![value("password"), value("game_token")],
            };
            let commands = world.app.state.woven.as_ref().unwrap().commands();
            let command = NewCommand::new(host.id.clone(), kind, CommandActor::System("test"));
            commands.enqueue(command).await.unwrap();
            let sent = until(&mut host.woven, |kind| {
                values_in(kind).is_some_and(|names| !names.contains(&"server_name"))
            })
            .await;
            let names = values_in(&sent.last().unwrap().kind).unwrap();
            let expected: &[&str] = if knows {
                &["password", "game_token"]
            } else {
                &["password"]
            };
            assert_eq!(names, expected, "{version}");
            host.close(world).await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_token_is_never_sent_to_a_woven_that_does_not_know_it() {
    a_game_token_for("0.2.0", false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_token_is_sent_to_a_woven_that_knows_it() {
    a_game_token_for("0.3.0", true).await;
}
