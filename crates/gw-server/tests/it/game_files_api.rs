//! Manual game files, version checks and the Woven download: streaming uploads, hashing, the
//! current-file switch, SSRF and redirect refusals, range downloads, host authorization and the
//! allow, deny and not-found rows of every route.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_support};

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};

use auth_support::Call;
use authz::{Case, Ctx, Relation, Who, World, authz_cases, case};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use gw_db::repo::commands::{
    ACTIVE, CommandRepo, CommandRow, Finish, QUEUED, RUNNING, SUCCEEDED, SqlCommandRepo,
};
use gw_db::repo::game_files::{GameFileRepo, SqlGameFileRepo};
use gw_protocol::command::CommandKind;
use gw_server::auth::hex;
use gw_server::catalog::games::{GameUsage, GameUsages, UsageFuture};
use gw_server::catalog::manual::version_check::VersionCheckJob;
use gw_server::jobs::registry::JobDeps;
use gw_server::jobs::{Job, JobContext, SystemClock};
use gw_server::woven::downloads;
use gw_server::woven::hosts::WovenPeer;
use harness::with_each_backend;
use serde_json::{Value, json};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use woven_support::rig;

const GAMES: &str = "/api/v1/games";
const SETTINGS: &str = "/api/v1/settings";
const UNKNOWN_GAME: &str = "/api/v1/games/00000000-0000-7000-8000-00000000dead";
const UNKNOWN_FILE: &str = "00000000-0000-7000-8000-00000000beef";
const BOUNDARY: &str = "gw-test-boundary";
const MIB: usize = 1024 * 1024;

pub async fn send(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut call = Call::new(method, path).ip(81);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

pub async fn new_game(world: &World, name: &str) -> String {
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

fn content(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| u8::try_from(i * 7 % 251).unwrap())
        .collect()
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
    who: Who,
    game: &str,
    body: Vec<u8>,
    declare_length: bool,
) -> (StatusCode, Value) {
    let mut call = Call::post(&format!("{GAMES}/{game}/files")).ip(82);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    let (mut parts, _) = call.build().into_parts();
    parts.headers.insert(
        header::CONTENT_TYPE,
        format!("multipart/form-data; boundary={BOUNDARY}")
            .parse()
            .unwrap(),
    );
    if declare_length {
        parts.headers.insert(
            header::CONTENT_LENGTH,
            body.len().to_string().parse().unwrap(),
        );
    }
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
        Who::Admin,
        game,
        multipart(&fields, Some((filename, bytes))),
        false,
    )
    .await
}

pub async fn files(world: &World, game: &str) -> Vec<Value> {
    let (status, list) = send(
        world,
        Who::Admin,
        Method::GET,
        &format!("{GAMES}/{game}/files"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    list.as_array().unwrap().clone()
}

pub async fn set_setting(world: &World, key: &str, value: Value) {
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

fn on_disk(world: &World, game: &str, file: &str) -> std::path::PathBuf {
    world.app.dir.path().join("files").join(game).join(file)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_3_mib_upload_is_hashed_stored_and_made_current() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let game = new_game(&world, "Uploads").await;
        let bytes = content(3 * MIB);
        let (status, file) = upload(
            &world,
            &game,
            "1.2.3",
            "../../evil/server.zip",
            &bytes,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{file}");
        assert_eq!(file["sha256"], hex(&Sha256::digest(&bytes)));
        assert_eq!(file["size"], bytes.len());
        assert_eq!(file["filename"], "server.zip");
        assert_eq!(file["format"], "zip");
        assert_eq!(file["is_current"], true);
        let id = file["id"].as_str().unwrap();
        assert_eq!(std::fs::read(on_disk(&world, &game, id)).unwrap(), bytes);
        let incoming = world.app.dir.path().join("files").join(".incoming");
        assert_eq!(std::fs::read_dir(incoming).unwrap().count(), 0);
        let (_, versions) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("{GAMES}/{game}/versions"),
            None,
        )
        .await;
        assert_eq!(versions[0]["version"], "1.2.3");
        assert_eq!(versions[0]["source"], "manual_upload");
        assert_eq!(files(&world, &game).await.len(), 1);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_size_cap_stops_a_stream_and_leaves_nothing_behind() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let game = new_game(&world, "Capped").await;
        set_setting(&world, "files.max_upload_bytes", json!(MIB)).await;
        let bytes = content(3 * MIB);
        let body = multipart(&[("version", "1.0")], Some(("a.bin", &bytes)));
        // No declared length: the cap trips while the body streams in.
        let (status, reply) = upload_raw(&world, Who::Admin, &game, body.clone(), false).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{reply}");
        assert_eq!(reply["code"], "file_too_large");
        // A declared length over the cap is refused before anything is read.
        let (status, _) = upload_raw(&world, Who::Admin, &game, body, true).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(files(&world, &game).await.len(), 0);
        let incoming = world.app.dir.path().join("files").join(".incoming");
        assert_eq!(std::fs::read_dir(incoming).unwrap().count(), 0);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_uploads_are_refused() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let game = new_game(&world, "Bad").await;
        let bytes = content(1024);
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("no version", multipart(&[], Some(("a.bin", &bytes)))),
            (
                "version after file",
                [
                    multipart(&[], Some(("a.bin", &bytes)))[..]
                        .strip_suffix(format!("--{BOUNDARY}--\r\n").as_bytes())
                        .unwrap()
                        .to_vec(),
                    multipart(&[("version", "1")], None),
                ]
                .concat(),
            ),
            (
                "bad version",
                multipart(&[("version", "1/../2")], Some(("a.bin", &bytes))),
            ),
            (
                "bad format",
                multipart(
                    &[("version", "1"), ("format", "rar")],
                    Some(("a.bin", &bytes)),
                ),
            ),
            (
                "unknown field",
                multipart(
                    &[("version", "1"), ("path", "/etc")],
                    Some(("a.bin", &bytes)),
                ),
            ),
            ("no file", multipart(&[("version", "1")], None)),
        ];
        for (what, body) in cases {
            let (status, reply) = upload_raw(&world, Who::Admin, &game, body, false).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{what}: {reply}");
        }
        assert_eq!(files(&world, &game).await.len(), 0);
        let (status, _) = send(
            &world,
            Who::Admin,
            Method::POST,
            &format!("{GAMES}/{game}/files"),
            Some(json!({ "version": "1" })),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "a JSON body is not an upload"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_manual_games_have_files() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (status, game) = send(
            &world,
            Who::Admin,
            Method::POST,
            GAMES,
            Some(json!({ "name": "Steamy", "source_kind": "steam", "supports_linux": true, "steam_server_app_id": 4020 })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{game}");
        let id = game["id"].as_str().unwrap();
        let (status, reply) = upload(&world, id, "1", "a.bin", b"x", false).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn set_current_flips_the_flag_and_follows_the_version() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let game = new_game(&world, "Flip").await;
        let (_, a) = upload(&world, &game, "1.0", "a.tar.gz", b"aaa", true).await;
        let (_, b) = upload(&world, &game, "2.0", "b.bin", b"bbb", false).await;
        assert_eq!(a["format"], "tar_gz");
        assert_eq!(b["format"], "binary");
        let current = |list: &[Value]| -> Vec<String> {
            list.iter()
                .filter(|f| f["is_current"] == true)
                .map(|f| f["version"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(current(&files(&world, &game).await), ["1.0"]);
        let path = |f: &Value| format!("{GAMES}/{game}/files/{}", f["id"].as_str().unwrap());
        let (status, patched) = send(
            &world,
            Who::Admin,
            Method::PATCH,
            &path(&b),
            Some(json!({ "current": true, "notes": "stable" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{patched}");
        assert_eq!(patched["is_current"], true);
        assert_eq!(patched["notes"], "stable");
        assert_eq!(current(&files(&world, &game).await), ["2.0"]);
        let (_, game_row) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("{GAMES}/{game}"),
            None,
        )
        .await;
        assert_eq!(game_row["latest_version"], "2.0");
        let (status, _) = send(
            &world,
            Who::Admin,
            Method::PATCH,
            &path(&a),
            Some(json!({ "current": false })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = send(
            &world,
            Who::Admin,
            Method::PATCH,
            &path(&a),
            Some(json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (_, back) = send(
            &world,
            Who::Admin,
            Method::PATCH,
            &path(&a),
            Some(json!({ "current": true, "version": "1.0.1" })),
        )
        .await;
        assert_eq!(back["version"], "1.0.1");
        assert_eq!(current(&files(&world, &game).await), ["1.0.1"]);
    })
    .await;
}

#[derive(Debug)]
struct WithServers(Mutex<Vec<String>>);

impl GameUsage for WithServers {
    fn game_ids_with_servers(&self) -> UsageFuture<'_> {
        Box::pin(async move { Ok(self.0.lock().unwrap().clone()) })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_current_file_is_kept_while_servers_use_the_game() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let game = new_game(&world, "In use").await;
        let (_, current) = upload(&world, &game, "1", "a.bin", b"aaa", true).await;
        let (_, spare) = upload(&world, &game, "2", "b.bin", b"bbb", false).await;
        GameUsages::register(Arc::new(WithServers(Mutex::new(vec![game.clone()]))));
        let path = |f: &Value| format!("{GAMES}/{game}/files/{}", f["id"].as_str().unwrap());
        let (status, reply) = send(&world, Who::Admin, Method::DELETE, &path(&current), None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{reply}");
        assert_eq!(reply["code"], "file_in_use");
        let (status, _) = send(&world, Who::Admin, Method::DELETE, &path(&spare), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(!on_disk(&world, &game, spare["id"].as_str().unwrap()).exists());
        assert!(on_disk(&world, &game, current["id"].as_str().unwrap()).exists());
        assert_eq!(files(&world, &game).await.len(), 1);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_current_file_of_a_game_without_servers_can_be_deleted() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let game = new_game(&world, "Free").await;
        let (_, file) = upload(&world, &game, "1", "a.bin", b"aaa", true).await;
        let path = format!("{GAMES}/{game}/files/{}", file["id"].as_str().unwrap());
        let (status, _) = send(&world, Who::Admin, Method::DELETE, &path, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(files(&world, &game).await.len(), 0);
    })
    .await;
}

// ---------------------------------------------------------------------------------------
// Woven download

fn peer(host: &str) -> WovenPeer {
    WovenPeer {
        host_id: host.to_owned(),
        serial: "01".into(),
    }
}

async fn download(
    world: &World,
    file: &str,
    peer: Option<WovenPeer>,
    headers: &[(&str, &str)],
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut request = Request::builder()
        .method(Method::GET)
        .uri(format!("/woven/v1/files/{file}"));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let mut request = request.body(Body::empty()).unwrap();
    if let Some(peer) = peer {
        request.extensions_mut().insert(peer);
    }
    let router = downloads::routes().with_state(world.app.state.clone());
    let response = router.oneshot(request).await.unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, headers, bytes.to_vec())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_woven_listener_serves_downloads_only_to_certified_hosts() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let request = Request::builder()
            .uri(format!("/woven/v1/files/{UNKNOWN_FILE}"))
            .body(Body::empty())
            .unwrap();
        let response = gw_server::woven::listener::router(world.app.state.clone())
            .oneshot(request)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    })
    .await;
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
async fn woven_downloads_need_an_install_in_progress_and_support_ranges() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let game = new_game(&world, "Downloads").await;
        let other_game = new_game(&world, "Other").await;
        let bytes = content(5000);
        let (_, file) = upload(&world, &game, "1.0", "my server.bin", &bytes, true).await;
        let id = file["id"].as_str().unwrap().to_owned();
        let (host, stranger) = (
            world.entities.host_own.clone(),
            world.entities.host_other.clone(),
        );
        start_install(&world, &host, &game, RUNNING).await;
        // An open install of another game does not help.
        start_install(&world, &stranger, &other_game, RUNNING).await;
        // Nor does an install that is still queued.
        let queued = new_game(&world, "Queued").await;
        let (_, queued_file) = upload(&world, &queued, "1", "q.bin", b"q", true).await;
        start_install(&world, &stranger, &queued, QUEUED).await;

        let (status, _, _) = download(&world, &id, None, &[]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "no certificate");
        let (status, _, _) = download(&world, &id, Some(peer(&stranger)), &[]).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "unrelated host");
        let queued_id = queued_file["id"].as_str().unwrap();
        let (status, _, _) = download(&world, queued_id, Some(peer(&stranger)), &[]).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "queued install");
        let (status, _, _) = download(&world, UNKNOWN_FILE, Some(peer(&host)), &[]).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, headers, body) = download(&world, &id, Some(peer(&host)), &[]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, bytes);
        let etag = format!("\"{}\"", hex(&Sha256::digest(&bytes)));
        assert_eq!(headers[header::ETAG], etag.as_str());
        assert_eq!(headers[header::ACCEPT_RANGES], "bytes");
        assert_eq!(
            headers[header::CONTENT_DISPOSITION],
            "attachment; filename=\"my_server.bin\""
        );

        let (status, headers, body) =
            download(&world, &id, Some(peer(&host)), &[("range", "bytes=100-")]).await;
        assert_eq!(status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(body, bytes[100..]);
        assert_eq!(headers[header::CONTENT_RANGE], "bytes 100-4999/5000");
        let (status, _, body) =
            download(&world, &id, Some(peer(&host)), &[("range", "bytes=10-19")]).await;
        assert_eq!(
            (status, body),
            (StatusCode::PARTIAL_CONTENT, bytes[10..20].to_vec())
        );
        let (status, _, body) =
            download(&world, &id, Some(peer(&host)), &[("range", "bytes=-5")]).await;
        assert_eq!(
            (status, body),
            (StatusCode::PARTIAL_CONTENT, bytes[4995..].to_vec())
        );
        let (status, headers, _) =
            download(&world, &id, Some(peer(&host)), &[("range", "bytes=5000-")]).await;
        assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(headers[header::CONTENT_RANGE], "bytes */5000");
        let (status, _, body) = download(
            &world,
            &id,
            Some(peer(&host)),
            &[("range", "bytes=100-"), ("if-range", "\"stale\"")],
        )
        .await;
        assert_eq!(
            (status, body.len()),
            (StatusCode::OK, 5000),
            "a stale If-Range is served whole"
        );
        let (status, _, body) = download(
            &world,
            &id,
            Some(peer(&host)),
            &[("if-none-match", etag.as_str())],
        )
        .await;
        assert_eq!((status, body.len()), (StatusCode::NOT_MODIFIED, 0));

        // The install ends: the host loses access.
        let repo = SqlGameFileRepo::new(world.app.db.clone());
        assert!(repo.get_any(&id).await.is_ok());
        sqlx_finish_installs(&world, &host).await;
        let (status, _, _) = download(&world, &id, Some(peer(&host)), &[]).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "install finished");
    })
    .await;
}

async fn sqlx_finish_installs(world: &World, host: &str) {
    let repo = SqlCommandRepo::new(world.app.db.clone());
    for row in repo.open_of_kind(host, "server_install").await.unwrap() {
        let finish = Finish {
            state: SUCCEEDED,
            at: "2026-01-02T00:00:00.000Z".into(),
            error_code: None,
            message: None,
            result_json: None,
            completed_after_expiry: false,
        };
        let (repo, id) = (repo.clone(), row.id.clone());
        world
            .app
            .db
            .tx(move |tx| {
                Box::pin(async move { repo.finish_in(tx, &id, ACTIVE, &finish).await.map(|_| ()) })
            })
            .await
            .unwrap();
    }
}

// ---------------------------------------------------------------------------------------
// Version checks against a local server

pub struct Reply {
    pub status: u16,
    pub location: Option<String>,
    pub body: Vec<u8>,
}

pub fn reply(body: impl Into<Vec<u8>>) -> Reply {
    Reply {
        status: 200,
        location: None,
        body: body.into(),
    }
}

fn redirect(to: &str) -> Reply {
    Reply {
        status: 302,
        location: Some(to.to_owned()),
        body: Vec::new(),
    }
}

/// A local HTTP server answering `GET path` from `routes(port, path)`.
pub async fn serve(routes: impl Fn(u16, &str) -> Reply + Send + Sync + 'static) -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let routes = Arc::new(routes);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let routes = Arc::clone(&routes);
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
    port
}

const JAR: &[u8] = b"pretend this is a server jar";

fn mojang(port: u16, path: &str, jar_sha1: &str) -> Reply {
    let base = format!("http://127.0.0.1:{port}");
    match path {
        "/manifest.json" => reply(
            json!({
                "latest": { "release": "1.21.4", "snapshot": "25w01a" },
                "versions": [
                    { "id": "25w01a", "url": format!("{base}/v/25w01a.json") },
                    { "id": "1.21.4", "url": format!("{base}/v/1.21.4.json") },
                ],
            })
            .to_string(),
        ),
        "/v/1.21.4.json" => reply(
            json!({
                "id": "1.21.4",
                "downloads": { "server": { "sha1": jar_sha1, "size": JAR.len(), "url": format!("{base}/server.jar") } },
            })
            .to_string(),
        ),
        "/server.jar" => reply(JAR),
        "/redirect" => redirect("http://localhost:1/elsewhere"),
        "/redirect-inside" => redirect(&format!("{base}/manifest.json")),
        _ => Reply {
            status: 404,
            location: None,
            body: Vec::new(),
        },
    }
}

fn setup(port: u16, auto_fetch: bool, manifest: &str) -> Value {
    json!({
        "enabled": true,
        "auto_fetch": auto_fetch,
        "allowed_download_hosts": ["127.0.0.1"],
        "config": {
            "url": format!("http://127.0.0.1:{port}{manifest}"),
            "version_selector": "latest.release",
            "follow": { "url_selector": "$.versions[?@.id=='{version}'].url" },
            "download_url_selector": "downloads.server.url",
            "hash_selector": "downloads.server.sha1",
            "hash_algo": "sha1",
        },
    })
}

fn sha1_of(bytes: &[u8]) -> String {
    hex(&Sha1::digest(bytes))
}

async fn check_api(
    world: &World,
    game: &str,
    tail: &str,
    method: Method,
    body: Value,
) -> (StatusCode, Value) {
    send(
        world,
        Who::Admin,
        method,
        &format!("{GAMES}/{game}/version-check{tail}"),
        Some(body),
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_dry_run_follows_a_manifest_and_reports_version_url_and_hash() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        set_setting(&world, "net.allowed_private_hosts", json!(["127.0.0.1"])).await;
        let game = new_game(&world, "Mojang").await;
        let sha1 = sha1_of(JAR);
        let sha = sha1.clone();
        let port = serve(move |port, path| mojang(port, path, &sha)).await;
        let (status, report) = check_api(
            &world,
            &game,
            "/test",
            Method::POST,
            setup(port, false, "/manifest.json"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{report}");
        assert_eq!(report["errors"], json!([]), "{report}");
        assert_eq!(report["version"], "1.21.4");
        assert_eq!(
            report["download_url"],
            format!("http://127.0.0.1:{port}/server.jar")
        );
        assert_eq!(report["hash"], sha1);
        assert!(
            report["follow_url"]
                .as_str()
                .unwrap()
                .ends_with("/v/1.21.4.json")
        );
        let (status, _) = check_api(&world, &game, "", Method::GET, Value::Null).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "a dry run stores nothing");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn selector_errors_are_reported_per_selector() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        set_setting(&world, "net.allowed_private_hosts", json!(["127.0.0.1"])).await;
        let game = new_game(&world, "Selectors").await;
        let port = serve(move |port, path| mojang(port, path, &sha1_of(JAR))).await;
        let mut body = setup(port, false, "/manifest.json");
        body["config"]["download_url_selector"] = json!("downloads.server.nope");
        body["config"]["hash_selector"] = json!("downloads.server.size");
        let (status, report) = check_api(&world, &game, "/test", Method::POST, body).await;
        assert_eq!(status, StatusCode::OK, "{report}");
        assert_eq!(report["version"], "1.21.4");
        let errors = report["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 2, "{report}");
        assert!(
            errors[0]
                .as_str()
                .unwrap()
                .contains("download_url_selector")
        );
        assert!(errors[1].as_str().unwrap().contains("hash_selector"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_private_address_is_refused_by_the_ssrf_guard() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let game = new_game(&world, "Private").await;
        for host in ["10.0.0.1", "169.254.169.254", "127.0.0.1"] {
            let body = json!({
                "enabled": true,
                "allowed_download_hosts": [host],
                "config": { "url": format!("https://{host}/v"), "version_selector": "." },
            });
            let (status, report) = check_api(&world, &game, "/test", Method::POST, body).await;
            assert_eq!(status, StatusCode::OK, "{report}");
            let errors = report["errors"].as_array().unwrap();
            assert_eq!(errors.len(), 1, "{host}: {report}");
            assert!(
                errors[0].as_str().unwrap().contains("refused"),
                "{host}: {report}"
            );
            assert_eq!(report["version"], Value::Null);
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_redirect_to_a_host_outside_the_allowed_hosts_is_refused() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        set_setting(
            &world,
            "net.allowed_private_hosts",
            json!(["127.0.0.1", "localhost"]),
        )
        .await;
        let game = new_game(&world, "Redirects").await;
        let port = serve(move |port, path| mojang(port, path, &sha1_of(JAR))).await;
        let (status, report) = check_api(
            &world,
            &game,
            "/test",
            Method::POST,
            setup(port, false, "/redirect"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{report}");
        let error = report["errors"][0].as_str().unwrap();
        assert!(error.contains("not an allowed host"), "{error}");
        // A redirect that stays on an allowed host is followed.
        let (_, report) = check_api(
            &world,
            &game,
            "/test",
            Method::POST,
            setup(port, false, "/redirect-inside"),
        )
        .await;
        assert_eq!(report["version"], "1.21.4", "{report}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn version_check_setups_are_validated() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let game = new_game(&world, "Validated").await;
        let good = || {
            json!({
                "enabled": true,
                "allowed_download_hosts": ["Downloads.Example.com"],
                "config": {
                    "url": "https://downloads.example.com/v.json",
                    "version_selector": "version",
                },
            })
        };
        let mutated = |edit: &dyn Fn(&mut Value)| {
            let mut body = good();
            edit(&mut body);
            body
        };
        let bad = [
            mutated(&|b| b["allowed_download_hosts"] = json!(["other.example.com"])),
            mutated(&|b| b["allowed_download_hosts"] = json!([])),
            mutated(&|b| b["allowed_download_hosts"] = json!(["https://downloads.example.com"])),
            mutated(&|b| b["config"]["url"] = json!("ftp://downloads.example.com/v")),
            mutated(&|b| b["config"]["url"] = json!("https://user@downloads.example.com/v")),
            mutated(&|b| b["config"]["version_selector"] = json!("$.[")),
            mutated(&|b| b["auto_fetch"] = json!(true)),
            mutated(&|b| b["config"]["extra"] = json!(1)),
        ];
        for body in bad {
            let (status, reply) = check_api(&world, &game, "", Method::PUT, body.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {reply}");
        }
        let (status, reply) = check_api(&world, &game, "", Method::PUT, good()).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(
            reply["allowed_download_hosts"],
            json!(["downloads.example.com"])
        );
        assert_eq!(reply["config"]["hash_algo"], "sha256");
        let (status, got) = check_api(&world, &game, "", Method::GET, Value::Null).await;
        assert_eq!((status, &got), (StatusCode::OK, &reply));
    })
    .await;
}

pub fn job(world: &World, settings: Arc<gw_server::settings::Settings>) -> VersionCheckJob {
    let state = &world.app.state;
    let deps = JobDeps::new(
        world.app.db.clone(),
        Arc::clone(&state.config),
        Arc::clone(&state.auth),
    )
    .unwrap()
    .with_settings(Some(settings))
    .with_events(Some(Arc::clone(&state.events)));
    VersionCheckJob::new(&deps)
}

/// Give `game` a server, which the hourly job asks for.
pub async fn give_server(world: &World, game: &str) {
    let (host, owner) = (&world.entities.host_own, &world.admin.0.id);
    crate::servers_manual_install::insert_server(&world.app.db, game, host, owner).await;
}

pub async fn run(job: &VersionCheckJob) -> String {
    let ctx = JobContext {
        run_id: "test".into(),
        cancel: CancellationToken::new(),
        progress: gw_server::jobs::Progress::detached(),
        input: serde_json::Value::Null,
        clock: Arc::new(SystemClock),
    };
    job.run(&ctx).await.unwrap().message
}

#[tokio::test(flavor = "multi_thread")]
async fn the_hourly_job_records_a_new_version_notifies_and_fetches_the_verified_file() {
    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db).await;
        set_setting(&world, "net.allowed_private_hosts", json!(["127.0.0.1"])).await;
        let game = new_game(&world, "Job").await;
        give_server(&world, &game).await;
        let sha1 = sha1_of(JAR);
        let port = serve(move |port, path| mojang(port, path, &sha1)).await;
        let (status, put) = check_api(
            &world,
            &game,
            "",
            Method::PUT,
            setup(port, true, "/manifest.json"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{put}");
        let job = job(&world, settings);

        let message = run(&job).await;
        assert!(
            message.contains("1 checked, 1 new versions, 0 failed"),
            "{message}"
        );
        let (_, row) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("{GAMES}/{game}"),
            None,
        )
        .await;
        assert_eq!(row["latest_version"], "1.21.4");
        let (_, versions) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("{GAMES}/{game}/versions"),
            None,
        )
        .await;
        assert_eq!(versions[0]["source"], "manual_url");
        let listed = files(&world, &game).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["version"], "1.21.4");
        assert_eq!(listed[0]["is_current"], true);
        assert_eq!(listed[0]["format"], "binary");
        assert_eq!(listed[0]["filename"], "server.jar");
        assert_eq!(listed[0]["sha256"], hex(&Sha256::digest(JAR)));
        assert_eq!(listed[0]["uploaded_by"], Value::Null);
        let id = listed[0]["id"].as_str().unwrap();
        assert_eq!(std::fs::read(on_disk(&world, &game, id)).unwrap(), JAR);
        let (_, check) = check_api(&world, &game, "", Method::GET, Value::Null).await;
        assert_eq!(check["last_error"], "");
        assert!(check["last_checked_at"].is_string());
        let (_, notes) = send(
            &world,
            Who::Admin,
            Method::GET,
            "/api/v1/notifications",
            None,
        )
        .await;
        assert!(notes.to_string().contains("1.21.4 is available"), "{notes}");

        let message = run(&job).await;
        assert!(message.contains("0 new versions"), "{message}");
        assert_eq!(
            files(&world, &game).await.len(),
            1,
            "the file is not fetched twice"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_that_misses_its_published_hash_is_not_kept() {
    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db).await;
        set_setting(&world, "net.allowed_private_hosts", json!(["127.0.0.1"])).await;
        let game = new_game(&world, "Tampered").await;
        give_server(&world, &game).await;
        let wrong = sha1_of(b"something else");
        let port = serve(move |port, path| mojang(port, path, &wrong)).await;
        let (status, put) = check_api(
            &world,
            &game,
            "",
            Method::PUT,
            setup(port, true, "/manifest.json"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{put}");
        let message = run(&job(&world, settings)).await;
        assert!(message.contains("1 failed"), "{message}");
        assert_eq!(files(&world, &game).await.len(), 0);
        let incoming = world.app.dir.path().join("files").join(".incoming");
        assert_eq!(std::fs::read_dir(incoming).unwrap().count(), 0);
        let (_, check) = check_api(&world, &game, "", Method::GET, Value::Null).await;
        assert!(
            check["last_error"]
                .as_str()
                .unwrap()
                .contains("published hash"),
            "{check}"
        );
        let repo = SqlGameFileRepo::new(world.app.db.clone());
        assert_eq!(repo.list(&game).await.unwrap().len(), 0);
    })
    .await;
}

// ---------------------------------------------------------------------------------------
// Authorization

#[tokio::test(flavor = "multi_thread")]
async fn every_route_has_allow_deny_and_not_found_rows() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let game = new_game(&world, "Authz").await;
        let (_, file) = upload(&world, &game, "1", "a.bin", b"aaa", false).await;
        let leak = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
        let files_path = leak(format!("{GAMES}/{game}/files"));
        let file_path = leak(format!("{files_path}/{}", file["id"].as_str().unwrap()));
        let unknown_file = leak(format!("{files_path}/{UNKNOWN_FILE}"));
        let unknown_files = leak(format!("{UNKNOWN_GAME}/files"));
        let unknown_game_file = leak(format!("{UNKNOWN_GAME}/files/{UNKNOWN_FILE}"));
        let check = leak(format!("{GAMES}/{game}/version-check"));
        let test = leak(format!("{check}/test"));
        let unknown_check = leak(format!("{UNKNOWN_GAME}/version-check"));
        let unknown_test = leak(format!("{unknown_check}/test"));
        let (ok, gone, unauth, forbidden, hidden, invalid) = (
            StatusCode::OK,
            StatusCode::NO_CONTENT,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
            StatusCode::BAD_REQUEST,
        );
        let own = Relation::Own;
        let row =
            |m: Method, p: &'static str, who: Who, expect: StatusCode| case(m, p, who, own, expect);
        let readers = [
            (Who::Admin, ok),
            (Who::Operator, ok),
            (Who::Owner, ok),
            (Who::Unrelated, ok),
            (Who::ServiceAccount, ok),
            (Who::Anonymous, unauth),
            (Who::Disabled, unauth),
        ];
        let writers = |allowed: StatusCode| {
            [
                (Who::Operator, forbidden),
                (Who::Owner, forbidden),
                (Who::Unrelated, forbidden),
                (Who::ServiceAccount, forbidden),
                (Who::Anonymous, unauth),
                (Who::Admin, allowed),
            ]
        };
        let rename: fn(&Ctx) -> Value = |_| json!({ "notes": "renamed" });
        let a_check: fn(&Ctx) -> Value = |_| {
            json!({
                "enabled": false,
                "allowed_download_hosts": ["downloads.example.com"],
                "config": { "url": "https://downloads.example.com/v", "version_selector": "." },
            })
        };
        // A private literal fails inside the guard before any request is made.
        let a_test: fn(&Ctx) -> Value = |_| {
            json!({
                "enabled": false,
                "allowed_download_hosts": ["10.0.0.1"],
                "config": { "url": "https://10.0.0.1/v", "version_selector": "." },
            })
        };
        let mut cases: Vec<Case> = Vec::new();
        for (who, expect) in readers {
            cases.push(row(Method::GET, files_path, who, expect));
        }
        cases.push(row(Method::GET, unknown_files, Who::Admin, hidden));
        cases.push(row(Method::GET, unknown_files, Who::Unrelated, hidden));
        cases.push(row(Method::GET, unknown_files, Who::Anonymous, unauth));
        // Uploads: the guard refuses before the body is read; an admin without a multipart
        // body reaches the handler and gets 400, and an unknown game is 404 first.
        for (who, expect) in writers(invalid) {
            cases.push(row(Method::POST, files_path, who, expect));
        }
        cases.push(row(Method::POST, unknown_files, Who::Admin, hidden));
        cases.push(row(Method::POST, unknown_files, Who::Operator, forbidden));
        for (who, expect) in writers(ok) {
            cases.push(row(Method::PATCH, file_path, who, expect).with_body(rename));
        }
        cases.push(row(Method::PATCH, unknown_file, Who::Admin, hidden).with_body(rename));
        cases.push(row(Method::PATCH, unknown_game_file, Who::Admin, hidden).with_body(rename));
        cases.push(row(Method::PATCH, unknown_file, Who::Operator, forbidden).with_body(rename));
        for (who, expect) in writers(gone) {
            cases.push(row(Method::DELETE, file_path, who, expect));
        }
        cases.push(row(Method::DELETE, unknown_file, Who::Admin, hidden));
        cases.push(row(Method::DELETE, unknown_game_file, Who::Admin, hidden));
        cases.push(row(Method::DELETE, unknown_file, Who::Operator, forbidden));
        // The version check holds a URL, so even reading it needs game.manage.
        for (who, expect) in writers(hidden) {
            cases.push(row(Method::GET, check, who, expect));
        }
        cases.push(row(Method::GET, unknown_check, Who::Admin, hidden));
        for (who, expect) in writers(ok) {
            cases.push(row(Method::PUT, check, who, expect).with_body(a_check));
        }
        cases.push(row(Method::PUT, unknown_check, Who::Admin, hidden).with_body(a_check));
        cases.push(row(Method::PUT, unknown_check, Who::Operator, forbidden).with_body(a_check));
        for (who, expect) in writers(ok) {
            cases.push(row(Method::POST, test, who, expect).with_body(a_test));
        }
        cases.push(row(Method::POST, unknown_test, Who::Admin, hidden).with_body(a_test));
        cases.push(row(Method::POST, unknown_test, Who::Operator, forbidden).with_body(a_test));
        authz_cases(&world, &cases).await;
    })
    .await;
}
