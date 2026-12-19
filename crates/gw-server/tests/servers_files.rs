//! The file manager: paths outside the server directory are refused before anything reaches
//! the host; transfer tokens are single-use and bound; listing, editing, downloads and
//! uploads move through the host over the transfer channel, which only the server's own host
//! may use; host refusals map to API errors; and the allow, deny and not-found rows of every
//! file route.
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
use authz::Relation::{Other, Own, Unknown};
use authz::{Case, Who, World, authz_cases, case};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use gw_db::Db;
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_protocol::command::{Command, CommandKind};
use gw_protocol::envelope::Body as Frame;
use gw_protocol::event::{CommandResult, Outcome, ResultData};
use gw_protocol::files::{DirEntry, FileKind, transfer_path};
use gw_server::rbac::Level;
use gw_server::woven::hosts::WovenPeer;
use harness::with_each_backend;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use uuid::Uuid;
use woven_session::{FakeWoven, Identity, hello, serve, stop};
use woven_support::rig;

const GAME: &str = "00000000-0000-7000-8000-0000000000fe";
const OLD: &str = "2020-01-01T00:00:00.000Z";

fn game_row() -> GameRow {
    GameRow {
        id: GAME.to_owned(),
        name: "Files Game".into(),
        slug: "files-game".into(),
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

fn profile_row(id: &str) -> ProfileRow {
    ProfileRow {
        id: id.to_owned(),
        game_id: GAME.to_owned(),
        kind: "server".to_owned(),
        name: format!("server {}", &id[..8]),
        owner_id: None,
        allow_auto_delete: false,
        origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
        review_required: false,
        definition_json: json!({ "schema_version": 1 }).to_string(),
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
        state_changed_at: None,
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
    let profile = profile_row(&row.override_profile_id);
    db.tx(move |tx| {
        Box::pin(async move {
            profiles.create_in(tx, &profile).await?;
            servers.create_in(tx, &row).await
        })
    })
    .await
    .unwrap();
}

async fn setup(db: Db) -> World {
    let (mut world, _) = rig(db.clone()).await;
    let games = SqlGameRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { games.create_in(tx, &game_row()).await }))
        .await
        .unwrap();
    for (id, host, owner) in [
        (
            world.entities.server_own.clone(),
            world.entities.host_own.clone(),
            world.owner.0.id.clone(),
        ),
        (
            world.entities.server_other.clone(),
            world.entities.host_other.clone(),
            world.other_owner.0.id.clone(),
        ),
    ] {
        insert_server(&db, server_row(&id, &host, &owner)).await;
    }
    world.app.state = gw_server::servers::start(world.app.state.clone()).unwrap();
    world
}

/// A raw response: status, headers and body bytes.
struct Raw {
    status: StatusCode,
    headers: header::HeaderMap,
    bytes: Vec<u8>,
}

impl Raw {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap_or(Value::Null)
    }
}

async fn send_raw(world: &World, request: Request<Body>) -> Raw {
    let response = world.app.router().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    Raw {
        status,
        headers,
        bytes,
    }
}

async fn admin(world: &World, method: Method, path: impl AsRef<str>, body: Option<Value>) -> Raw {
    let mut call = Call::new(method, path.as_ref()).ip(84);
    if let Some(cookie) = world.session_for(Who::Admin).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    send_raw(world, call.build()).await
}

async fn admin_bytes(
    world: &World,
    method: Method,
    path: impl AsRef<str>,
    content_type: impl AsRef<str>,
    body: Vec<u8>,
) -> Raw {
    let cookie = world.session_for(Who::Admin).await.unwrap();
    let mut request = Call::new(method, path.as_ref())
        .ip(84)
        .cookie(&cookie)
        .build();
    request.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_str(content_type.as_ref()).unwrap(),
    );
    *request.body_mut() = Body::from(body);
    send_raw(world, request).await
}

async fn token(world: &World, server: &str, path: &str, direction: &str) -> String {
    let reply = admin(
        world,
        Method::POST,
        format!("/api/v1/servers/{server}/files/transfers"),
        Some(json!({ "path": path, "direction": direction })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json());
    reply.json()["token"].as_str().unwrap().to_owned()
}

/// A request from Woven `host_id` on the transfer channel.
async fn channel(world: &World, host_id: &str, method: Method, uri: String, body: Vec<u8>) -> Raw {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::from(body))
        .unwrap();
    request.extensions_mut().insert(WovenPeer {
        host_id: host_id.to_owned(),
        serial: String::new(),
    });
    let response = gw_server::servers::files::woven_routes()
        .with_state(world.app.state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    Raw {
        status,
        headers,
        bytes,
    }
}

/// Runs an API call and the fake host's side together. When the call ends first (it was refused
/// before reaching the host) the host side gets a moment to finish and is then dropped.
async fn exchange(call: impl Future<Output = Raw>, answer: impl Future<Output = ()>) -> Raw {
    tokio::pin!(call, answer);
    let mut answered = false;
    loop {
        tokio::select! {
            raw = &mut call => {
                if !answered {
                    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), &mut answer).await;
                }
                return raw;
            }
            () = &mut answer, if !answered => answered = true,
        }
    }
}

async fn next(woven: &mut FakeWoven) -> Command {
    loop {
        let command = woven.command().await;
        if matches!(command.kind, CommandKind::DesiredStateSync { .. }) {
            woven.ack(command.command_id).await;
            woven.result(command.command_id, Outcome::Succeeded).await;
            continue;
        }
        woven.ack(command.command_id).await;
        return command;
    }
}

async fn reply(woven: &mut FakeWoven, command: &Command, data: ResultData) {
    woven
        .send(Frame::Result(CommandResult {
            command_id: command.command_id,
            outcome: Outcome::Succeeded,
            data: Some(data),
        }))
        .await;
}

async fn fail(woven: &mut FakeWoven, command: &Command, code: &str) {
    woven
        .result(
            command.command_id,
            Outcome::Failed {
                code: code.into(),
                message: format!("{code} on the host"),
            },
        )
        .await;
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

const BAD_PATHS: [&str; 7] = [
    "../../etc/passwd",
    "/etc/passwd",
    "C:\\Windows\\win.ini",
    "a/../../b",
    "\\\\host\\share",
    "save.dat:stream",
    "CON",
];

fn encoded(path: &str) -> String {
    path.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'_' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn paths_outside_the_server_are_refused_before_the_host() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let world = setup(db).await;
            let id = world.entities.server_own.clone();
            for bad in BAD_PATHS {
                let q = encoded(bad);
                for (method, path, body) in [
                    (
                        Method::GET,
                        format!("/api/v1/servers/{id}/files?path={q}"),
                        None,
                    ),
                    (
                        Method::GET,
                        format!("/api/v1/servers/{id}/files/content?path={q}"),
                        None,
                    ),
                    (
                        Method::PUT,
                        format!("/api/v1/servers/{id}/files/content?path={q}"),
                        None,
                    ),
                    (
                        Method::DELETE,
                        format!("/api/v1/servers/{id}/files?path={q}"),
                        None,
                    ),
                    (
                        Method::POST,
                        format!("/api/v1/servers/{id}/files/rename"),
                        Some(json!({ "from": bad, "to": "ok.txt" })),
                    ),
                    (
                        Method::POST,
                        format!("/api/v1/servers/{id}/files/rename"),
                        Some(json!({ "from": "ok.txt", "to": bad })),
                    ),
                    (
                        Method::POST,
                        format!("/api/v1/servers/{id}/files/mkdir"),
                        Some(json!({ "path": bad })),
                    ),
                    (
                        Method::POST,
                        format!("/api/v1/servers/{id}/files/transfers"),
                        Some(json!({ "path": bad, "direction": "download" })),
                    ),
                ] {
                    let reply = admin(&world, method.clone(), &path, body).await;
                    assert_eq!(
                        reply.status,
                        StatusCode::BAD_REQUEST,
                        "{method} {path} {bad}"
                    );
                    assert_eq!(reply.json()["code"], "invalid_path", "{method} {path}");
                }
            }
            assert!(
                world
                    .app
                    .audit
                    .actions()
                    .iter()
                    .all(|a| !a.starts_with("server.file"))
            );
            world.app.state.shutdown.cancel();
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn transfer_tokens_are_single_use_and_bound() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let world = setup(db).await;
            let id = world.entities.server_own.clone();
            let download = |path: &str, token: &str| {
                format!(
                    "/api/v1/servers/{id}/files/download?path={}&token={token}",
                    encoded(path)
                )
            };
            // A token for another path is refused and spent.
            let t = token(&world, &id, "a.txt", "download").await;
            let reply = admin(&world, Method::GET, &download("b.txt", &t), None).await;
            assert_eq!(reply.status, StatusCode::FORBIDDEN);
            assert_eq!(reply.json()["code"], "invalid_transfer_token");
            let reply = admin(&world, Method::GET, &download("a.txt", &t), None).await;
            assert_eq!(reply.status, StatusCode::FORBIDDEN);

            // A good token passes once; the host is offline, so the download itself fails.
            let t = token(&world, &id, "a.txt", "download").await;
            let reply = admin(&world, Method::GET, &download("a.txt", &t), None).await;
            assert_eq!(reply.status, StatusCode::CONFLICT);
            assert_eq!(reply.json()["code"], "host_offline");
            let reply = admin(&world, Method::GET, &download("a.txt", &t), None).await;
            assert_eq!(reply.status, StatusCode::FORBIDDEN);

            // A download token does not upload, nor works on another server.
            let t = token(&world, &id, "a.txt", "download").await;
            let upload = format!("/api/v1/servers/{id}/files/upload?path=a.txt&token={t}");
            let reply = admin(&world, Method::POST, &upload, None).await;
            assert_eq!(reply.status, StatusCode::FORBIDDEN);
            let other = world.entities.server_other.clone();
            let t = token(&world, &id, "a.txt", "download").await;
            let reply = admin(
                &world,
                Method::GET,
                format!("/api/v1/servers/{other}/files/download?path=a.txt&token={t}"),
                None,
            )
            .await;
            assert_eq!(reply.status, StatusCode::FORBIDDEN);
            let reply = admin(&world, Method::GET, &download("a.txt", "nonsense"), None).await;
            assert_eq!(reply.status, StatusCode::FORBIDDEN);
            world.app.state.shutdown.cancel();
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn files_move_through_the_host_on_the_transfer_channel() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let world = setup(db.clone()).await;
            let (port, handle) = serve(&world).await;
            let identity = Identity::enroll(&world, 43).await;
            let mut woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
            let host = identity.host_id.clone();
            let id = Uuid::new_v4().to_string();
            insert_server(&db, server_row(&id, &host, &world.owner.0.id)).await;
            let base = format!("/api/v1/servers/{id}/files");

            // Listing: directories first.
            let call = admin(&world, Method::GET, format!("{base}?path=world"), None);
            let answer = async {
                let command = next(&mut woven).await;
                let CommandKind::FileList { path, .. } = &command.kind else {
                    panic!("unexpected {:?}", command.kind);
                };
                assert_eq!(path, "world");
                let entry = |name: &str, kind| DirEntry {
                    name: name.into(),
                    kind,
                    size_bytes: 3,
                    modified_at: Some(5),
                };
                let entries = vec![
                    entry("level.dat", FileKind::File),
                    entry("region", FileKind::Dir),
                    entry("escape", FileKind::Link),
                ];
                reply(
                    &mut woven,
                    &command,
                    ResultData::DirListing {
                        entries,
                        truncated: false,
                        skipped: 1,
                    },
                )
                .await;
            };
            let listing = exchange(call, answer).await;
            assert_eq!(listing.status, StatusCode::OK, "{}", listing.json());
            let names: Vec<_> = listing.json()["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["name"].as_str().unwrap().to_owned())
                .collect();
            assert_eq!(names, ["region", "escape", "level.dat"]);
            assert_eq!(listing.json()["entries"][1]["kind"], "link");
            assert_eq!(listing.json()["skipped"], 1);

            // A stale save: the host fetches the content once, then refuses it.
            let text = b"motd=changed\n".to_vec();
            let call = admin(
                &world,
                Method::PUT,
                format!("{base}/content?path=server.properties&expected_modified_at=1000"),
                Some(json!({ "content": "motd=changed\n" })),
            );
            let answer = async {
                let command = next(&mut woven).await;
                let CommandKind::FileWrite {
                    path,
                    transfer_id,
                    size_bytes,
                    sha256,
                    expected_modified_at,
                    overwrite,
                    ..
                } = command.kind.clone()
                else {
                    panic!("unexpected {:?}", command.kind);
                };
                assert_eq!(path, "server.properties");
                assert_eq!(size_bytes, text.len() as u64);
                assert_eq!(sha256, hex(&text));
                assert_eq!(expected_modified_at, Some(1000));
                assert!(!overwrite);
                let uri = transfer_path(transfer_id);
                let stranger = channel(&world, "other-host", Method::GET, uri.clone(), vec![]).await;
                assert_eq!(stranger.status, StatusCode::NOT_FOUND);
                let fetched = channel(&world, &host, Method::GET, uri.clone(), vec![]).await;
                assert_eq!(fetched.status, StatusCode::OK);
                assert_eq!(fetched.bytes, text);
                let again = channel(&world, &host, Method::GET, uri, vec![]).await;
                assert_eq!(again.status, StatusCode::NOT_FOUND);
                fail(&mut woven, &command, "stale_file").await;
            };
            let saved = exchange(call, answer).await;
            assert_eq!(saved.status, StatusCode::CONFLICT, "{}", saved.json());
            assert_eq!(saved.json()["code"], "stale_file");
            let audited = world
                .app
                .audit
                .events()
                .into_iter()
                .find(|e| e.action == "server.file_write")
                .expect("write audited");
            let changes = audited.changes.unwrap().to_string();
            assert!(changes.contains("server.properties"), "{changes}");
            assert!(!changes.contains("motd"), "{changes}");

            // A download streams the chunks as an attachment.
            let t = token(&world, &id, "logs/latest log.txt", "download").await;
            let call = admin(
                &world,
                Method::GET,
                format!("{base}/download?path=logs%2Flatest%20log.txt&token={t}"),
                None,
            );
            let answer = async {
                let command = next(&mut woven).await;
                let CommandKind::FileRead {
                    path, transfer_id, ..
                } = command.kind.clone()
                else {
                    panic!("unexpected {:?}", command.kind);
                };
                assert_eq!(path, "logs/latest log.txt");
                let uri = |offset: u64, eof: bool| {
                    format!(
                        "{}?offset={offset}&size=6&modified_at=7&eof={eof}",
                        transfer_path(transfer_id)
                    )
                };
                let stranger =
                    channel(&world, "other-host", Method::PUT, uri(0, false), b"abc".to_vec())
                        .await;
                assert_eq!(stranger.status, StatusCode::NOT_FOUND);
                let first = channel(&world, &host, Method::PUT, uri(0, false), b"abc".to_vec()).await;
                assert_eq!(first.status, StatusCode::NO_CONTENT);
                let last = channel(&world, &host, Method::PUT, uri(3, true), b"def".to_vec()).await;
                assert_eq!(last.status, StatusCode::NO_CONTENT);
                reply(
                    &mut woven,
                    &command,
                    ResultData::FileSent {
                        size_bytes: 6,
                        modified_at: 7,
                    },
                )
                .await;
            };
            let download = exchange(call, answer).await;
            assert_eq!(download.status, StatusCode::OK);
            assert_eq!(download.bytes, b"abcdef");
            let h = |name: &str| download.headers[name].to_str().unwrap().to_owned();
            assert_eq!(h("content-type"), "application/octet-stream");
            assert_eq!(
                h("content-disposition"),
                "attachment; filename=\"latest_log.txt\""
            );
            assert_eq!(h("x-content-type-options"), "nosniff");
            assert_eq!(h("cache-control"), "no-store");
            assert_eq!(h("content-length"), "6");
            assert!(world.app.audit.actions().contains(&"server.file_download"));

            // A file with more than one hard link is refused by the host.
            let call = admin(
                &world,
                Method::GET,
                format!("{base}/content?path=planted.txt"),
                None,
            );
            let answer = async {
                let command = next(&mut woven).await;
                assert!(matches!(command.kind, CommandKind::FileRead { .. }));
                fail(&mut woven, &command, "untrusted_file").await;
            };
            let read = exchange(call, answer).await;
            assert_eq!(read.status, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(read.json()["code"], "untrusted_file");

            // An upload is staged, fetched by the host and reported.
            let content = vec![7_u8; 100_000];
            let t = token(&world, &id, "mods/pack.zip", "upload").await;
            let boundary = "gwboundary";
            let mut body = format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"../x\"\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .into_bytes();
            body.extend_from_slice(&content);
            body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
            let call = admin_bytes(
                &world,
                Method::POST,
                format!("{base}/upload?path=mods%2Fpack.zip&token={t}"),
                format!("multipart/form-data; boundary={boundary}"),
                body,
            );
            let answer = async {
                let command = next(&mut woven).await;
                let CommandKind::FileWrite {
                    path,
                    transfer_id,
                    size_bytes,
                    sha256,
                    ..
                } = command.kind.clone()
                else {
                    panic!("unexpected {:?}", command.kind);
                };
                assert_eq!(path, "mods/pack.zip");
                assert_eq!(size_bytes, content.len() as u64);
                assert_eq!(sha256, hex(&content));
                let fetched =
                    channel(&world, &host, Method::GET, transfer_path(transfer_id), vec![]).await;
                assert_eq!(fetched.bytes, content);
                reply(
                    &mut woven,
                    &command,
                    ResultData::FileWritten {
                        size_bytes,
                        modified_at: 9,
                    },
                )
                .await;
            };
            let uploaded = exchange(call, answer).await;
            assert_eq!(uploaded.status, StatusCode::OK, "{}", uploaded.json());
            assert_eq!(uploaded.json()["modified_at"], 9);
            assert_eq!(uploaded.json()["path"], "mods/pack.zip");
            assert!(world.app.audit.actions().contains(&"server.file_upload"));

            woven.close().await;
            stop(&world, handle).await;
        })
    })
    .await;
}

fn rename_body(_: &authz::Ctx) -> Value {
    json!({ "from": "a.txt", "to": "b.txt" })
}

fn mkdir_body(_: &authz::Ctx) -> Value {
    json!({ "path": "new" })
}

fn download_token_body(_: &authz::Ctx) -> Value {
    json!({ "path": "a.txt", "direction": "download" })
}

fn upload_token_body(_: &authz::Ctx) -> Value {
    json!({ "path": "a.txt", "direction": "upload" })
}

#[tokio::test(flavor = "multi_thread")]
async fn file_routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let (created, conflict, unauth, forbidden, hidden) = (
            StatusCode::CREATED,
            StatusCode::CONFLICT,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
        );
        let mut cases: Vec<Case> = Vec::new();
        // Allowed callers reach the host check: the seeded hosts are offline (409).
        let reads = [
            (Who::Admin, Own, conflict),
            (Who::Owner, Own, conflict),
            (Who::Granted(Level::Edit), Own, conflict),
            (Who::Granted(Level::Configure), Own, conflict),
            (Who::Granted(Level::Start), Own, forbidden),
            (Who::Granted(Level::View), Own, forbidden),
            (Who::Unrelated, Own, hidden),
            (Who::Owner, Other, hidden),
            (Who::Admin, Unknown, hidden),
            (Who::Anonymous, Own, unauth),
            (Who::Disabled, Own, unauth),
        ];
        for (who, rel, expect) in reads {
            for path in [
                "/api/v1/servers/{server}/files?path=",
                "/api/v1/servers/{server}/files/content?path=a.txt",
            ] {
                cases.push(case(Method::GET, path, who, rel, expect));
            }
            let issued = if expect == conflict { created } else { expect };
            cases.push(
                case(
                    Method::POST,
                    "/api/v1/servers/{server}/files/transfers",
                    who,
                    rel,
                    issued,
                )
                .with_body(download_token_body),
            );
        }
        // Configure may read but not change files.
        let writes = [
            (Who::Admin, Own, conflict),
            (Who::Owner, Own, conflict),
            (Who::Granted(Level::Edit), Own, conflict),
            (Who::Granted(Level::Configure), Own, forbidden),
            (Who::Granted(Level::View), Own, forbidden),
            (Who::Unrelated, Own, hidden),
            (Who::Owner, Other, hidden),
            (Who::Admin, Unknown, hidden),
            (Who::Anonymous, Own, unauth),
        ];
        for (who, rel, expect) in writes {
            cases.push(case(
                Method::PUT,
                "/api/v1/servers/{server}/files/content?path=a.txt",
                who,
                rel,
                expect,
            ));
            cases.push(case(
                Method::DELETE,
                "/api/v1/servers/{server}/files?path=a.txt",
                who,
                rel,
                expect,
            ));
            cases.push(
                case(
                    Method::POST,
                    "/api/v1/servers/{server}/files/rename",
                    who,
                    rel,
                    expect,
                )
                .with_body(rename_body),
            );
            cases.push(
                case(
                    Method::POST,
                    "/api/v1/servers/{server}/files/mkdir",
                    who,
                    rel,
                    expect,
                )
                .with_body(mkdir_body),
            );
            cases.push(case(
                Method::POST,
                "/api/v1/servers/{server}/files/repair-permissions",
                who,
                rel,
                expect,
            ));
            let issued = if expect == conflict { created } else { expect };
            cases.push(
                case(
                    Method::POST,
                    "/api/v1/servers/{server}/files/transfers",
                    who,
                    rel,
                    issued,
                )
                .with_body(upload_token_body),
            );
        }
        authz_cases(&world, &cases).await;
        world.app.state.shutdown.cancel();
    })
    .await;
}
