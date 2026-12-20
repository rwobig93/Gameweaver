//! The routes behind the UI follow-ups: the permission summaries of servers and hosts, the
//! account lookup for sharing dialogs and the display name of the caller.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;
#[path = "support/woven_session.rs"]
mod woven_session;
#[path = "support/woven.rs"]
mod woven_support;

use auth_support::Call;
use authz::Relation::{Own, Unknown};
use authz::{Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_db::repo::roles::USER_ROLE_ID;
use gw_server::rbac::catalog::{Level, Verb};
use harness::with_each_backend;
use serde_json::{Value, json};
use woven_support::rig;

const GAME: &str = "00000000-0000-7000-8000-0000000000ee";
const OLD: &str = "2020-01-01T00:00:00.000Z";
const SERVER_PERMISSIONS: &str = "/api/v1/servers/{server}/permissions";
const HOST_PERMISSIONS: &str = "/api/v1/hosts/{host}/permissions";
const HOST_WATCH: &str = "/api/v1/hosts/{host}/watch";
const LOOKUP: &str = "/api/v1/users/lookup?q=lookup";
const PROFILE: &str = "/api/v1/me/profile";

fn game_row() -> GameRow {
    GameRow {
        id: GAME.to_owned(),
        name: "Permissions Game".into(),
        slug: "permissions-game".into(),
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
        created_at: OLD.into(),
        updated_at: OLD.into(),
        developers: "[]".into(),
        publishers: "[]".into(),
        genres: "[]".into(),
    }
}

fn profile_row(id: &str, kind: &str) -> ProfileRow {
    ProfileRow {
        id: id.to_owned(),
        game_id: GAME.to_owned(),
        kind: kind.to_owned(),
        name: format!("{kind} {}", &id[..8]),
        owner_id: None,
        allow_auto_delete: false,
        origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
        review_required: false,
        definition_json: json!({"schema_version": 1}).to_string(),
        schema_version: 1,
        version: 1,
        created_at: OLD.into(),
        updated_at: OLD.into(),
    }
}

fn server_row(id: &str, host: &str, owner: &str) -> GameServerRow {
    GameServerRow {
        id: id.to_owned(),
        name: format!("server {}", &id[..8]),
        owner_id: Some(owner.to_owned()),
        host_id: host.to_owned(),
        game_id: GAME.to_owned(),
        override_profile_id: gw_db::new_id(),
        shared_profile_id: None,
        desired_state: "stopped".into(),
        actual_state: "stopped".into(),
        state_reason: None,
        state_changed_at: Some(OLD.into()),
        build_version: String::new(),
        config_hash: String::new(),
        config_revision: 0,
        game_port: None,
        peer_port: None,
        query_port: None,
        rcon_port: None,
        password_secret_id: None,
        admin_password_secret_id: None,
        rcon_password_secret_id: None,
        is_private: false,
        eula_accepted_by: None,
        eula_accepted_at: None,
        max_players: None,
        memory_min_mb: None,
        memory_max_mb: None,
        delete_requested_at: None,
        delete_backups: false,
        delete_command_id: None,
        version: 1,
        created_at: OLD.into(),
        updated_at: OLD.into(),
    }
}

async fn insert_server(db: &Db, row: GameServerRow) {
    let (profiles, servers) = (
        SqlProfileRepo::new(db.clone()),
        SqlGameServerRepo::new(db.clone()),
    );
    let profile = profile_row(&row.override_profile_id, "server");
    db.tx(move |tx| {
        Box::pin(async move {
            profiles.create_in(tx, &profile).await?;
            servers.create_in(tx, &row).await
        })
    })
    .await
    .unwrap();
}

/// A world whose own server exists in the database, owned by the Owner account.
async fn seeded(db: Db) -> World {
    let (mut world, _) = rig(db.clone()).await;
    let (games, profiles) = (
        SqlGameRepo::new(db.clone()),
        SqlProfileRepo::new(db.clone()),
    );
    let default = profile_row(&gw_db::new_id(), "default");
    db.tx(move |tx| {
        Box::pin(async move {
            games.create_in(tx, &game_row()).await?;
            profiles.create_in(tx, &default).await
        })
    })
    .await
    .unwrap();
    insert_server(
        &db,
        server_row(
            &world.entities.server_own,
            &world.entities.host_own,
            &world.owner.0.id,
        ),
    )
    .await;
    world.app.state = gw_server::servers::start(world.app.state.clone()).unwrap();
    world
}

async fn call(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut call = Call::new(method, path).ip(95);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

fn verbs_of(body: &Value) -> Vec<String> {
    body["verbs"]
        .as_array()
        .unwrap_or_else(|| panic!("no verbs in {body}"))
        .iter()
        .map(|verb| verb.as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_summary_routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let world = seeded(db).await;
        let (ok, unauth, hidden) = (
            StatusCode::OK,
            StatusCode::UNAUTHORIZED,
            StatusCode::NOT_FOUND,
        );
        let cases = vec![
            case(Method::GET, SERVER_PERMISSIONS, Who::Anonymous, Own, unauth),
            case(Method::GET, SERVER_PERMISSIONS, Who::Disabled, Own, unauth),
            case(Method::GET, SERVER_PERMISSIONS, Who::Admin, Own, ok),
            case(Method::GET, SERVER_PERMISSIONS, Who::Owner, Own, ok),
            case(
                Method::GET,
                SERVER_PERMISSIONS,
                Who::Granted(Level::View),
                Own,
                ok,
            ),
            case(Method::GET, SERVER_PERMISSIONS, Who::Unrelated, Own, hidden),
            case(Method::GET, SERVER_PERMISSIONS, Who::Admin, Unknown, hidden),
            case(Method::GET, HOST_PERMISSIONS, Who::Anonymous, Own, unauth),
            case(Method::GET, HOST_PERMISSIONS, Who::Admin, Own, ok),
            case(Method::GET, HOST_PERMISSIONS, Who::Owner, Own, ok),
            case(Method::GET, HOST_PERMISSIONS, Who::Admin, Unknown, hidden),
            case(Method::GET, HOST_WATCH, Who::Anonymous, Own, unauth),
            case(Method::GET, HOST_WATCH, Who::Admin, Own, ok),
            case(Method::GET, HOST_WATCH, Who::Owner, Own, ok),
            case(Method::GET, HOST_WATCH, Who::Unrelated, Own, hidden),
            case(Method::GET, HOST_WATCH, Who::Admin, Unknown, hidden),
            case(Method::PUT, HOST_WATCH, Who::Anonymous, Own, unauth),
            case(Method::PUT, HOST_WATCH, Who::Admin, Own, ok),
            case(Method::PUT, HOST_WATCH, Who::Owner, Own, ok),
            case(Method::PUT, HOST_WATCH, Who::Unrelated, Own, hidden),
            case(Method::PUT, HOST_WATCH, Who::Admin, Unknown, hidden),
            case(Method::DELETE, HOST_WATCH, Who::Anonymous, Own, unauth),
            case(Method::DELETE, HOST_WATCH, Who::Admin, Own, ok),
            case(Method::DELETE, HOST_WATCH, Who::Owner, Own, ok),
            case(Method::DELETE, HOST_WATCH, Who::Unrelated, Own, hidden),
            case(Method::DELETE, HOST_WATCH, Who::Admin, Unknown, hidden),
        ];
        authz_cases(&world, &cases).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_summary_lists_only_what_the_caller_holds_on_that_server() {
    with_each_backend(|db, _| async move {
        let world = seeded(db).await;
        let path = format!("/api/v1/servers/{}/permissions", world.entities.server_own);

        let (status, owner) = call(&world, Who::Owner, Method::GET, &path, None).await;
        assert_eq!(status, StatusCode::OK, "{owner}");
        assert_eq!(owner["owner"], true);
        assert_eq!(owner["admin"], false);
        let owner_verbs = verbs_of(&owner);
        for verb in [
            "server.start",
            "server.edit",
            "server.delete",
            "server.permissions",
        ] {
            assert!(owner_verbs.iter().any(|v| v == verb), "{verb} in {owner}");
        }
        assert!(
            owner_verbs.iter().all(|v| v.starts_with("server.")),
            "only server verbs: {owner}"
        );

        let (_, viewer) = call(&world, Who::Granted(Level::View), Method::GET, &path, None).await;
        assert_eq!(viewer["owner"], false);
        assert_eq!(verbs_of(&viewer), vec!["server.view".to_owned()]);

        let (_, starter) = call(&world, Who::Granted(Level::Start), Method::GET, &path, None).await;
        assert!(
            verbs_of(&starter).contains(&"server.start".to_owned()),
            "{starter}"
        );
        assert!(
            !verbs_of(&starter).contains(&"server.delete".to_owned()),
            "{starter}"
        );

        let (_, admin) = call(&world, Who::Admin, Method::GET, &path, None).await;
        assert_eq!(admin["admin"], true);
        assert!(
            verbs_of(&admin).contains(&"server.delete".to_owned()),
            "{admin}"
        );
        assert!(
            !verbs_of(&admin).iter().any(|v| v == "user.manage"),
            "global verbs of other kinds are not listed: {admin}"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_host_summary_shows_the_owner_the_host_verbs() {
    with_each_backend(|db, _| async move {
        let world = seeded(db).await;
        let path = format!("/api/v1/hosts/{}/permissions", world.entities.host_own);
        let (status, owner) = call(&world, Who::Owner, Method::GET, &path, None).await;
        assert_eq!(status, StatusCode::OK, "{owner}");
        assert_eq!(owner["owner"], true);
        let verbs = verbs_of(&owner);
        for verb in ["host.view", "host.manage", "host.permissions"] {
            assert!(verbs.iter().any(|v| v == verb), "{verb} in {owner}");
        }
        assert!(
            verbs
                .iter()
                .all(|v| v.starts_with("host.") || v.starts_with("server."))
        );
    })
    .await;
}

async fn lookup_world(db: Db) -> World {
    let mut world = World::new(db).await;
    world
        .add_user("usermgr", &[USER_ROLE_ID], &[Verb::UserManage])
        .await;
    for name in ["lookup-ada", "lookup-adam", "lookup-adele"] {
        world.add_user(name, &[USER_ROLE_ID], &[]).await;
    }
    world
}

#[tokio::test(flavor = "multi_thread")]
async fn the_lookup_is_for_people_who_share_or_manage_accounts() {
    with_each_backend(|db, _| async move {
        let world = lookup_world(db).await;
        let (ok, unauth, forbidden) = (
            StatusCode::OK,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
        );
        let cases = vec![
            case(Method::GET, LOOKUP, Who::Anonymous, Own, unauth),
            case(Method::GET, LOOKUP, Who::Disabled, Own, unauth),
            case(Method::GET, LOOKUP, Who::Unrelated, Own, forbidden),
            case(
                Method::GET,
                LOOKUP,
                Who::Granted(Level::View),
                Own,
                forbidden,
            ),
            case(
                Method::GET,
                LOOKUP,
                Who::Granted(Level::Permission),
                Own,
                ok,
            ),
            case(Method::GET, LOOKUP, Who::Owner, Own, ok),
            case(Method::GET, LOOKUP, Who::Named("usermgr"), Own, ok),
            case(Method::GET, LOOKUP, Who::Admin, Own, ok),
        ];
        authz_cases(&world, &cases).await;

        let (status, found) = call(&world, Who::Admin, Method::GET, LOOKUP, None).await;
        assert_eq!(status, StatusCode::OK, "{found}");
        let names: Vec<&str> = found
            .as_array()
            .unwrap()
            .iter()
            .map(|user| user["display_name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["lookup-ada", "lookup-adam", "lookup-adele"]);
        for user in found.as_array().unwrap() {
            let keys: Vec<&String> = user.as_object().unwrap().keys().collect();
            assert_eq!(keys, ["display_name", "id"], "only id and name: {user}");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_lookup_is_short_capped_and_leaves_out_other_kinds_of_account() {
    with_each_backend(|db, _| async move {
        let mut world = lookup_world(db).await;
        for index in 0..12 {
            let name: &'static str = Box::leak(format!("cap-user-{index:02}").into_boxed_str());
            world.add_user(name, &[USER_ROLE_ID], &[]).await;
        }
        let (status, body) = call(
            &world,
            Who::Admin,
            Method::GET,
            "/api/v1/users/lookup?q=a",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let (status, body) = call(
            &world,
            Who::Admin,
            Method::GET,
            "/api/v1/users/lookup",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

        let (_, capped) = call(
            &world,
            Who::Admin,
            Method::GET,
            "/api/v1/users/lookup?q=cap-user",
            None,
        )
        .await;
        assert_eq!(capped.as_array().unwrap().len(), 10, "{capped}");

        let (_, disabled) = call(
            &world,
            Who::Admin,
            Method::GET,
            "/api/v1/users/lookup?q=w-disabled",
            None,
        )
        .await;
        assert_eq!(disabled, json!([]), "disabled accounts are not offered");
        let (_, service) = call(
            &world,
            Who::Admin,
            Method::GET,
            "/api/v1/users/lookup?q=w-service",
            None,
        )
        .await;
        assert_eq!(service, json!([]), "service accounts are not offered");
        let (_, email) = call(
            &world,
            Who::Admin,
            Method::GET,
            "/api/v1/users/lookup?q=example",
            None,
        )
        .await;
        assert_eq!(email, json!([]), "only display names are searched");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_caller_changes_their_display_name_and_it_is_audited() {
    with_each_backend(|db, _| async move {
        let world = World::new(db).await;
        let (status, view) = call(
            &world,
            Who::Unrelated,
            Method::PATCH,
            PROFILE,
            Some(json!({ "display_name": "  Ada Lovelace  " })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{view}");
        assert_eq!(view["display_name"], "Ada Lovelace");
        let (_, session) = call(&world, Who::Unrelated, Method::GET, "/api/v1/session", None).await;
        assert_eq!(session["user"]["display_name"], "Ada Lovelace");
        assert!(
            world
                .app
                .audit
                .actions()
                .contains(&"user.display_name_change"),
            "{:?}",
            world.app.audit.actions()
        );

        for bad in [
            json!({ "display_name": "" }),
            json!({ "display_name": "   " }),
            json!({ "display_name": "x".repeat(65) }),
            json!({ "display_name": "line\nbreak" }),
            json!({ "display_name": "ok", "username": "other" }),
            json!({}),
        ] {
            let (status, body) = call(
                &world,
                Who::Unrelated,
                Method::PATCH,
                PROFILE,
                Some(bad.clone()),
            )
            .await;
            assert!(
                status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY,
                "{bad} gave {status}: {body}"
            );
        }
        let (_, unchanged) =
            call(&world, Who::Unrelated, Method::GET, "/api/v1/session", None).await;
        assert_eq!(unchanged["user"]["display_name"], "Ada Lovelace");

        let (status, _) = call(
            &world,
            Who::Anonymous,
            Method::PATCH,
            PROFILE,
            Some(json!({ "display_name": "Mallory" })),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    })
    .await;
}
