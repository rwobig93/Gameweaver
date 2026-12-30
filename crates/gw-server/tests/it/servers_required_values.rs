//! Values a game cannot start without: generated for a new server, asked for on an existing one,
//! and shown again only when Gameweaver made them up.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::servers_api::{GAME, default_definition, send, send_with, setup};
use crate::{authz, harness};

use authz::{Who, World};
use axum::http::{Method, StatusCode, header};
use gw_db::repo::commands::CommandRepo;
use gw_db::repo::game_servers::{GameServerRepo, SqlGameServerRepo};
use gw_db::repo::hosts::{HostHello, HostTelemetryRepo, SqlHostRepo};
use gw_db::repo::licenses::{GameLicenseRepo, SqlGameLicenseRepo};
use gw_db::repo::profiles::{ProfileRepo, SqlProfileRepo};
use harness::with_each_backend;
use serde_json::{Value, json};

const SERVERS: &str = "/api/v1/servers";

/// Makes the game need an admin password from now on, as an update of its default does.
async fn need_admin_password(world: &World, generate: bool) {
    let mut definition = default_definition();
    definition["launch"][0]["args"] = json!(["-admin", "{{gw.admin_password}}"]);
    let mut spec = json!({ "required": true });
    if generate {
        spec["generate"] = json!(true);
    }
    definition["values"] = json!({ "admin_password": spec });
    set_definition(world, &definition).await;
}

/// The host has a Woven that knows such definitions, and announces `capabilities`.
async fn connected(world: &World, capabilities: &str) {
    let hello = HostHello {
        os: "linux",
        arch: "x86_64",
        woven_version: "0.3.0",
        failed_versions: "[]",
        capabilities,
    };
    let host = &world.entities.host_own;
    let hosts = SqlHostRepo::new(world.db().clone());
    hosts.set_hello(host, &hello).await.unwrap();
}

async fn set_definition(world: &World, definition: &Value) {
    connected(world, "[]").await;
    let db = world.db().clone();
    let profiles = SqlProfileRepo::new(db.clone());
    let mut row = profiles.default_for_game(GAME).await.unwrap().unwrap();
    row.definition_json = definition.to_string();
    let version = row.version;
    db.tx(move |tx| Box::pin(async move { profiles.update_in(tx, &row, version).await }))
        .await
        .unwrap();
}

async fn create(world: &World, name: &str, admin: Option<&str>) -> Value {
    let mut body = json!({
        "name": name, "host_id": world.entities.host_own, "game_id": GAME,
    });
    if let Some(admin) = admin {
        body["admin_password"] = json!(admin);
    }
    let (status, created) = send(world, Who::Owner, Method::POST, SERVERS, Some(body)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let path = format!("{SERVERS}/{}", created["server"]["id"].as_str().unwrap());
    let (status, server) = send(world, Who::Owner, Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK, "{server}");
    server
}

async fn reveal(world: &World, who: Who, server: &str, kind: &str) -> (StatusCode, Value) {
    let path = format!("{SERVERS}/{server}/secrets/{kind}/reveal");
    send(world, who, Method::POST, &path, None).await
}

async fn act(world: &World, server: &str, action: &str) -> (StatusCode, Value) {
    let path = format!("{SERVERS}/{server}/{action}");
    send(world, Who::Owner, Method::POST, &path, None).await
}

async fn change(world: &World, server: &str, kind: &str, body: Value) -> (StatusCode, Value) {
    let path = format!("{SERVERS}/{server}/secrets/{kind}");
    send(world, Who::Owner, Method::PUT, &path, Some(body)).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_server_gets_a_password_unless_its_creator_sets_one() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        need_admin_password(&world, true).await;

        let made = create(&world, "Made", None).await;
        assert_eq!(made["admin_password_set"], true);
        assert_eq!(
            made["generated_passwords"],
            json!(["admin_password", "rcon_password"])
        );
        assert_eq!(made["missing_values"], json!([]));
        let id = made["id"].as_str().unwrap();
        let (status, shown) = reveal(&world, Who::Owner, id, "admin_password").await;
        assert_eq!(status, StatusCode::OK, "{shown}");
        let value = shown["value"].as_str().unwrap().to_owned();
        assert_eq!(value.len(), 24);
        assert!(value.bytes().all(|b| b.is_ascii_alphanumeric()));
        let other = create(&world, "Other", None).await;
        let other = reveal(
            &world,
            Who::Owner,
            other["id"].as_str().unwrap(),
            "admin_password",
        );
        assert_ne!(other.await.1["value"], value.as_str());

        // Looking is on record, what was seen is not.
        let events = world.app.audit.events();
        let look = events
            .iter()
            .find(|e| e.action == "server.secret.reveal")
            .expect("an audit entry");
        assert!(!format!("{look:?}").contains(&value));

        // A password that a person set is used, and never shown.
        let typed = uuid::Uuid::new_v4().simple().to_string();
        let own = create(&world, "Own", Some(&typed)).await;
        assert_eq!(own["generated_passwords"], json!(["rcon_password"]));
        let id = own["id"].as_str().unwrap();
        let (status, refused) = reveal(&world, Who::Owner, id, "admin_password").await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(refused["code"], "password_not_shown");
        assert!(!refused.to_string().contains(&typed));
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_existing_server_is_asked_for_a_password_and_never_given_one() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let server = world.entities.server_own.clone();
        let path = format!("{SERVERS}/{server}");
        need_admin_password(&world, true).await;

        for action in ["start", "restart"] {
            let (status, refused) = act(&world, &server, action).await;
            assert_eq!(status, StatusCode::CONFLICT, "{refused}");
            assert_eq!(refused["code"], "value_required");
            let message = refused["message"].as_str().unwrap();
            assert!(message.contains("an admin password"), "{message}");
        }
        let repo = SqlGameServerRepo::new(world.db().clone());
        let row = repo.get(&server).await.unwrap();
        assert_eq!(row.admin_password_secret_id, None, "nothing was made up");
        assert_eq!(row.desired_state, "stopped");
        let commands = world.app.state.woven.as_ref().unwrap().commands();
        for kind in ["server_start", "server_restart", "launch_values_set"] {
            let open = commands.repo().open_of_kind(&row.host_id, kind).await;
            assert!(open.unwrap().is_empty(), "{kind} was queued");
        }
        let (_, read) = send(&world, Who::Owner, Method::GET, &path, None).await;
        assert_eq!(read["missing_values"], json!(["admin_password"]));

        // An update of a stopped server starts nothing; one of a running server would.
        let (status, body) = act(&world, &server, "update").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let id = server.clone();
        let running = repo.clone();
        world
            .db()
            .tx(move |tx| {
                Box::pin(async move {
                    let at = "2020-01-02T00:00:00.000Z";
                    running.set_desired_in(tx, &id, "running", at).await
                })
            })
            .await
            .unwrap();
        let (status, refused) = act(&world, &server, "update").await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["code"], "value_required");

        // Asking for a generated one is enough, and then it cannot be cleared.
        let both = json!({ "value": uuid::Uuid::new_v4().to_string(), "generate": true });
        let (status, _) = change(&world, &server, "admin_password", both).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let generate = json!({ "value": null, "generate": true });
        let (status, body) = change(&world, &server, "admin_password", generate).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(
            reveal(&world, Who::Owner, &server, "admin_password")
                .await
                .0,
            StatusCode::OK
        );
        let clear = || json!({ "value": null });
        let (status, refused) = change(&world, &server, "admin_password", clear()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            refused.to_string().contains("cannot be cleared"),
            "{refused}"
        );
        let (status, _) = change(&world, &server, "rcon_password", clear()).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "the game does not need it");
        let (status, body) = act(&world, &server, "start").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");

        // A password somebody sets instead is not shown any more.
        let typed = json!({ "value": uuid::Uuid::new_v4().simple().to_string() });
        let (status, _) = change(&world, &server, "admin_password", typed).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(
            reveal(&world, Who::Owner, &server, "admin_password")
                .await
                .0,
            StatusCode::CONFLICT
        );
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_password_that_is_not_generated_can_be_set_after_the_creation() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        need_admin_password(&world, false).await;
        let path = format!(
            "{SERVERS}/create-options?game_id={GAME}&host_id={}",
            world.entities.host_own
        );
        let (_, options) = send(&world, Who::Owner, Method::GET, &path, None).await;
        assert_eq!(
            options["passwords"],
            json!([{
                "kind": "admin_password", "required": true, "generated": false,
                "label": null, "help": null, "url": null, "rule": null,
            }])
        );

        let server = create(&world, "Later", None).await;
        assert_eq!(server["admin_password_set"], false);
        assert_eq!(server["missing_values"], json!(["admin_password"]));
        let id = server["id"].as_str().unwrap();
        assert_eq!(act(&world, id, "start").await.1["code"], "value_required");
        let typed = json!({ "value": uuid::Uuid::new_v4().simple().to_string() });
        change(&world, id, "admin_password", typed).await;
        assert_eq!(act(&world, id, "start").await.0, StatusCode::ACCEPTED);
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_that_cannot_take_a_setting_out_gets_no_empty_one() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let server = world.entities.server_own.clone();
        let mut definition = default_definition();
        definition["resources"][0]["items"] = json!([{
            "category": "Server", "key": "Admin", "value": "{{gw.admin_password}}",
            "omit_when_empty": true,
        }]);
        set_definition(&world, &definition).await;

        let (status, refused) = act(&world, &server, "start").await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["code"], "woven_too_old");
        let typed = json!({ "value": uuid::Uuid::new_v4().simple().to_string() });
        change(&world, &server, "admin_password", typed).await;
        let (status, body) = act(&world, &server, "start").await;
        assert_eq!(status, StatusCode::ACCEPTED, "nothing to take out: {body}");

        connected(&world, r#"["config_remove"]"#).await;
        change(&world, &server, "admin_password", json!({ "value": null })).await;
        let (status, body) = act(&world, &server, "restart").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_is_only_for_a_game_that_takes_one_and_is_never_shown() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let server = world.entities.server_own.clone();
        let path = format!("{SERVERS}/{server}");
        let token = format!("tk^{}", uuid::Uuid::new_v4().simple());
        let set = || json!({ "value": token });

        // A game without a token: nothing to fill in and nothing to store.
        let (status, refused) = change(&world, &server, "game_token", set()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(refused.to_string().contains("takes no token"), "{refused}");
        assert!(!refused.to_string().contains(&token));
        let (_, read) = send(&world, Who::Owner, Method::GET, &path, None).await;
        assert_eq!(read["value_help"], json!([]));

        let mut definition = default_definition();
        definition["launch"][0]["args"] = json!(["-token={{gw.game_token}}"]);
        let page = "https://example.com/tokens";
        let told = json!({ "required": true, "help": "Create one per server", "url": page });
        definition["values"] = json!({ "game_token": told });
        set_definition(&world, &definition).await;
        let options = format!("{SERVERS}/create-options?game_id={GAME}");
        let (_, options) = send(&world, Who::Owner, Method::GET, &options, None).await;
        assert_eq!(options["passwords"][0]["kind"], "game_token");
        assert_eq!(options["passwords"][0]["url"], page);
        let (_, read) = send(&world, Who::Owner, Method::GET, &path, None).await;
        assert_eq!(read["missing_values"], json!(["game_token"]));
        assert_eq!(read["value_help"][0]["help"], "Create one per server");
        let (_, refused) = act(&world, &server, "start").await;
        assert_eq!(refused["code"], "value_required");
        let message = refused["message"].as_str().unwrap();
        assert!(message.contains("a game token") && !message.contains("generated"));

        // Only the company behind the game can make one.
        let generate = json!({ "value": null, "generate": true });
        let (status, _) = change(&world, &server, "game_token", generate).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        for bad in ["a b", "a\n", "-a", ""] {
            let (status, _) = change(&world, &server, "game_token", json!({ "value": bad })).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad:?}");
        }
        let (status, body) = change(&world, &server, "game_token", set()).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let (_, read) = send(&world, Who::Owner, Method::GET, &path, None).await;
        assert_eq!(read["game_token_set"], true);
        assert_eq!(read["generated_passwords"], json!([]));
        assert!(!read.to_string().contains(&token));
        let (status, refused) = reveal(&world, Who::Owner, &server, "game_token").await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(!refused.to_string().contains(&token));
        assert_eq!(act(&world, &server, "start").await.0, StatusCode::ACCEPTED);
        assert!(!format!("{:?}", world.app.audit.events()).contains(&token));

        // A new server takes it with the creation.
        let mut body = json!({
            "name": "With token", "host_id": world.entities.host_own, "game_id": GAME,
        });
        body["game_token"] = json!(token);
        let (status, made) = send(&world, Who::Owner, Method::POST, SERVERS, Some(body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{made}");
        assert_eq!(made["server"]["game_token_set"], true);
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_limit_with_a_default_may_stay_unset_and_a_variable_is_open_to_editors() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let server = world.entities.server_own.clone();
        let path = format!("{SERVERS}/{server}");
        let mut definition = default_definition();
        definition["launch"][0]["args"] = json!(["{{gw.var.map}}?MaxPlayers={{gw.max_players}}"]);
        definition["values"] = json!({ "max_players": { "default": 20 } });
        definition["variables"] = json!({
            "map": { "default": "Island", "choices": ["Island", "Desert"] },
        });
        set_definition(&world, &definition).await;

        let options = format!("{SERVERS}/create-options?game_id={GAME}");
        let (_, options) = send(&world, Who::Owner, Method::GET, &options, None).await;
        let limit = &options["settings"][0];
        assert_eq!(limit["name"], "max_players");
        assert_eq!(
            (&limit["required"], &limit["game_default"]),
            (&json!(false), &json!(20))
        );
        let body = json!({
            "name": "Defaults", "host_id": world.entities.host_own, "game_id": GAME,
        });
        let (status, made) = send(&world, Who::Owner, Method::POST, SERVERS, Some(body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{made}");
        assert_eq!(made["server"]["max_players"], Value::Null);

        let choose = async |variables: Value| {
            let (_, read) = send(&world, Who::Owner, Method::GET, &path, None).await;
            let document = json!({
                "schema_version": 2, "resources": [], "launch": [], "variables": variables,
            });
            let version = format!("\"{}\"", read["version"]);
            let (status, body, _) = send_with(
                &world,
                Who::Owner,
                Method::PATCH,
                &path,
                Some(json!({ "override": document })),
                &[(header::IF_MATCH, &version)],
            )
            .await;
            (status, body)
        };
        let (status, saved) = choose(json!({ "map": "Desert" })).await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        let config = format!("{path}/effective-config");
        let (_, config) = send(&world, Who::Owner, Method::GET, &config, None).await;
        let resolved = &config["resolved"];
        assert_eq!(resolved["variables"]["map"]["value"], "Desert", "{config}");
        assert_eq!(
            resolved["launch"][0]["step"]["args"][0],
            "Desert?MaxPlayers={{gw.max_players}}"
        );
        let (status, _) = choose(json!({ "map": "a\" -x" })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_required_named_value_is_asked_at_the_creation_and_before_a_start() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let mut definition = default_definition();
        definition["launch"][0]["args"] =
            json!(["-address", "{{gw.var.address}}", "-token", "{{gw.game_token}}"]);
        definition["variables"] = json!({
            "address": { "label": "Host address", "help": "Players connect to it", "required": true },
        });
        definition["values"] = json!({ "game_token": { "label": "Player ID", "required": true } });
        let old = create(&world, "Old", None).await;
        set_definition(&world, &definition).await;

        let options = format!("{SERVERS}/create-options?game_id={GAME}");
        let (_, options) = send(&world, Who::Owner, Method::GET, &options, None).await;
        assert_eq!(
            options["variables"],
            json!([{
                "name": "address", "label": "Host address", "choices": [],
                "help": "Players connect to it", "url": null,
            }])
        );
        assert_eq!(options["passwords"][0]["label"], "Player ID");
        let new = async |variables: Option<Value>| {
            let mut body = json!({
                "name": "New", "host_id": world.entities.host_own, "game_id": GAME,
            });
            if let Some(variables) = variables {
                body["variables"] = variables;
            }
            send(&world, Who::Owner, Method::POST, SERVERS, Some(body)).await
        };
        for (variables, why) in [
            (None, "Host address"),
            (Some(json!({ "address": "a b\"" })), "variables.address"),
            (Some(json!({ "address": "192.0.2.10", "other": "x" })), "variables.other"),
        ] {
            let (status, refused) = new(variables).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
            assert!(refused.to_string().contains(why), "{refused}");
        }
        let (status, made) = new(Some(json!({ "address": "192.0.2.10" }))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{made}");
        let path = format!("{SERVERS}/{}", made["server"]["id"].as_str().unwrap());
        let config = format!("{path}/effective-config");
        let (_, config) = send(&world, Who::Owner, Method::GET, &config, None).await;
        let step = &config["resolved"]["launch"][0]["step"];
        assert_eq!(step["args"][1], "192.0.2.10", "{config}");
        let (_, server) = send(&world, Who::Owner, Method::GET, &path, None).await;
        assert_eq!(server["missing_variables"], json!([]));

        // A server from before the update of the game is asked, and can still be edited.
        let id = old["id"].as_str().unwrap();
        let path = format!("{SERVERS}/{id}");
        let (_, server) = send(&world, Who::Owner, Method::GET, &path, None).await;
        assert_eq!(
            server["missing_variables"],
            json!([{ "name": "address", "label": "Host address" }])
        );
        for action in ["start", "restart", "update"] {
            let (status, refused) = act(&world, id, action).await;
            assert_eq!(status, StatusCode::CONFLICT, "{action}: {refused}");
            assert_eq!(refused["code"], "value_required", "{refused}");
            assert!(refused.to_string().contains("Host address"), "{refused}");
        }
        let (_, refused) = act(&world, id, "start").await;
        assert!(refused.to_string().contains("Player ID"), "{refused}");
        let body = json!({ "expected_version": server["version"], "name": "Renamed" });
        let (status, saved) = send(&world, Who::Owner, Method::PATCH, &path, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_and_password_follow_the_rule_of_the_game_when_they_are_entered() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let old = create(&world, "Old; name", None).await;
        let mut definition = default_definition();
        definition["launch"][0]["args"] = json!([
            "-n={{gw.server_name}}",
            "-p={{gw.password}}",
            "-r={{gw.rcon_password}}"
        ]);
        definition["values"] = json!({
            "server_name": { "rule": { "max_length": 9, "letters_digits_and": " " } },
            "password": { "rule": { "without": "-+;" } },
            "rcon_password": { "rule": { "max_length": 12 } },
        });
        set_definition(&world, &definition).await;

        let options = format!("{SERVERS}/create-options?game_id={GAME}");
        let (_, options) = send(&world, Who::Owner, Method::GET, &options, None).await;
        assert_eq!(options["name"]["rule"]["max_length"], 9, "{options}");
        assert_eq!(options["passwords"][0]["rule"]["without"], "-+;");
        let typed = uuid::Uuid::new_v4().simple().to_string();
        let new = async |name: &str, password: String| {
            let body = json!({
                "name": name, "host_id": world.entities.host_own, "game_id": GAME,
                "password": password,
            });
            send(&world, Who::Owner, Method::POST, SERVERS, Some(body)).await
        };
        for (name, password, field) in [
            ("New; one", typed.clone(), "name: "),
            ("Much too long", typed.clone(), "name: "),
            ("New one", format!("{typed};"), "password: "),
        ] {
            let (status, refused) = new(name, password).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
            let text = refused.to_string();
            assert!(
                text.contains(field) && text.contains("the game takes"),
                "{text}"
            );
            assert!(!text.contains(&typed), "{text}");
        }
        let (status, made) = new("New one", typed.clone()).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{made}");
        // What Gameweaver makes up fits the game.
        let id = made["server"]["id"].as_str().unwrap();
        let (_, shown) = reveal(&world, Who::Owner, id, "rcon_password").await;
        assert_eq!(shown["value"].as_str().unwrap().len(), 12);

        // A name from before the rule stops nothing until somebody changes it.
        let id = old["id"].as_str().unwrap();
        let path = format!("{SERVERS}/{id}");
        assert_eq!(act(&world, id, "start").await.0, StatusCode::ACCEPTED);
        let rename = async |name: &str| {
            let (_, server) = send(&world, Who::Owner, Method::GET, &path, None).await;
            let body =
                json!({ "expected_version": server["version"], "name": name, "is_private": true });
            send(&world, Who::Owner, Method::PATCH, &path, Some(body))
                .await
                .0
        };
        assert_eq!(rename("Old; name").await, StatusCode::OK);
        assert_eq!(rename("Old; other").await, StatusCode::BAD_REQUEST);
        assert_eq!(rename("Old name").await, StatusCode::OK);
        let bad = json!({ "value": format!("{typed}+") });
        let (status, refused) = change(&world, id, "password", bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        assert!(!refused.to_string().contains(&typed));
        let good = json!({ "value": typed });
        assert!(change(&world, id, "password", good).await.0.is_success());
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_config_item_that_only_the_host_could_fill_is_refused_and_never_lost_silently() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let server = create(&world, "Alpha", None).await;
        let path = format!("{SERVERS}/{}", server["id"].as_str().unwrap());
        let overlay = json!({ "schema_version": 1, "resources": [{ "key": "folder", "items": [
            { "category": "S", "key": "Home", "value": "{{gw.install_dir}}" }
        ] }] });
        let mut definition = default_definition();
        let files = definition["resources"].as_array_mut().unwrap();
        files.push(json!({
            "key": "folder", "kind": "config_file", "content": "ini", "path_linux": "f.ini",
            "items": [{ "category": "S", "key": "Home", "value": "x" }]
        }));
        set_definition(&world, &definition).await;

        let body = json!({ "expected_version": server["version"], "override": overlay });
        let (status, refused) = send(&world, Who::Admin, Method::PATCH, &path, Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        assert!(refused.to_string().contains("known only to the host"));
        for (kind, document) in [
            ("shared", overlay),
            ("default", {
                let mut whole = definition.clone();
                let items =
                    json!([{ "category": "S", "key": "Home", "value": "{{gw.install_dir}}" }]);
                whole["resources"]
                    .as_array_mut()
                    .unwrap()
                    .last_mut()
                    .unwrap()["items"] = items;
                whole
            }),
        ] {
            let body = json!({
                "game_id": GAME, "kind": kind, "name": "New", "definition": document
            });
            let profiles = "/api/v1/profiles";
            let (status, refused) =
                send(&world, Who::Admin, Method::POST, profiles, Some(body)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
            assert!(
                refused.to_string().contains("known only to the host"),
                "{refused}"
            );
        }

        // One that an earlier release stored says that it is not written.
        let last = definition["resources"]
            .as_array_mut()
            .unwrap()
            .last_mut()
            .unwrap();
        last["items"][0]["value"] = json!("{{gw.install_dir}}");
        set_definition(&world, &definition).await;
        let config = format!("{path}/effective-config");
        let (status, shown) = send(&world, Who::Owner, Method::GET, &config, None).await;
        assert_eq!(status, StatusCode::OK, "{shown}");
        assert_eq!(shown["issues"], json!([]));
        assert!(
            shown["warnings"]
                .to_string()
                .contains("known only to the host")
        );
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_with_a_license_waits_for_somebody_to_accept_it() {
    with_each_backend(|db, _| async move {
        const URL: &str = "https://example.com/license";
        let world = setup(db).await;
        connected(&world, "[]").await;
        let server = create(&world, "Before", None).await;
        let id = server["id"].as_str().unwrap().to_owned();
        assert_eq!(server["license"], Value::Null);
        let licenses = SqlGameLicenseRepo::new(world.db().clone());
        let (rows, running) = (
            SqlGameServerRepo::new(world.db().clone()),
            SqlGameServerRepo::new(world.db().clone()),
        );
        let run = id.clone();
        world
            .db()
            .tx(move |tx| {
                Box::pin(async move {
                    licenses.set_in(tx, GAME, Some(URL)).await?;
                    let at = "2020-01-02T00:00:00.000Z";
                    running.set_desired_in(tx, &run, "running", at).await
                })
            })
            .await
            .unwrap();

        // Nobody is asked for a server that runs, and nothing stops it.
        let commands = world.app.state.woven.as_ref().unwrap().commands();
        let before = rows.get(&id).await.unwrap();
        for action in ["install", "update", "start", "restart"] {
            let (status, refused) = act(&world, &id, action).await;
            assert_eq!(status, StatusCode::CONFLICT, "{action}: {refused}");
            assert_eq!(refused["code"], "acceptance_required");
            assert!(refused.to_string().contains(URL), "{refused}");
            let kind = format!("server_{action}");
            let open = commands.repo().open_of_kind(&before.host_id, &kind).await;
            let open = open.unwrap();
            assert!(
                action == "install" || open.is_empty(),
                "{action} was queued"
            );
        }
        assert_eq!(rows.get(&id).await.unwrap().desired_state, "running");
        let path = format!("{SERVERS}/{id}");
        let (_, read) = send(&world, Who::Owner, Method::GET, &path, None).await;
        assert_eq!(read["license"], json!({ "url": URL }));
        assert_eq!(read["eula_accepted_at"], Value::Null);
        let (status, body) = act(&world, &id, "stop").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");

        // A new server is refused without an answer, and the wizard is told what to ask.
        let mut body = json!({
            "name": "New", "host_id": world.entities.host_own, "game_id": GAME,
        });
        for answer in [None, Some(false)] {
            if let Some(answer) = answer {
                body["eula_accepted"] = json!(answer);
            }
            let sent = Some(body.clone());
            let (status, refused) = send(&world, Who::Owner, Method::POST, SERVERS, sent).await;
            assert_eq!(status, StatusCode::CONFLICT, "{refused}");
            assert_eq!(refused["code"], "acceptance_required");
        }
        let options = format!(
            "{SERVERS}/create-options?game_id={GAME}&host_id={}",
            world.entities.host_own
        );
        let (_, options) = send(&world, Who::Owner, Method::GET, &options, None).await;
        assert_eq!(
            options["acceptances"],
            json!([{ "kind": "eula", "required": true, "url": URL }])
        );
        body["eula_accepted"] = json!(true);
        let (status, made) = send(&world, Who::Owner, Method::POST, SERVERS, Some(body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{made}");

        // The one that was there before starts once somebody accepted.
        let version = rows.get(&id).await.unwrap().version;
        let accept = json!({ "expected_version": version, "eula_accepted": true });
        let (status, body) = send(&world, Who::Owner, Method::PATCH, &path, Some(accept)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body["eula_accepted_at"].is_string());
        let (status, body) = act(&world, &id, "start").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        world.app.state.shutdown.cancel();
    })
    .await;
}
