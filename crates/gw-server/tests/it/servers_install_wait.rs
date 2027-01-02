//! Installs that wait for the file the version check downloads, against a local vendor: nothing is
//! asked without a server, one download serves every waiting install, and failure, cancellation,
//! deletion, a restart and an old file all end the wait.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::game_files::{GameFileRepo, GameFileRow, SqlGameFileRepo};
use gw_db::repo::games::{GameRepo, SqlGameRepo};
use gw_db::repo::install_waits::{InstallWaitRepo, InstallWaitRow, SqlInstallWaitRepo};
use gw_db::repo::licenses::{GameLicenseRepo, SqlGameLicenseRepo};
use gw_db::repo::profiles::{ProfileRepo, SqlProfileRepo};
use gw_protocol::command::{Command, CommandKind};
use gw_protocol::event::Outcome;
use gw_protocol::install::ArtifactSource;
use gw_server::auth::{hex, now, timestamp};
use gw_server::settings::Settings;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::authz::{Who, World};
use crate::game_files_api::{files, job, run, send, set_setting};
use crate::harness::with_each_backend;
use crate::servers_manual_install::{game_row, insert_server, profile_row};
use crate::woven_session::{FakeWoven, Identity, WAIT, hello, serve, stop};
use crate::woven_support::{add_file, add_game_file, rig};

const SERVERS: &str = "/api/v1/servers";
const GAME: &str = "00000000-0000-7000-8000-0000000000e1";
const PACKAGE: &[u8] = b"the newest server package";

/// The pages of a vendor. The package arrives only half while the vendor holds it.
struct Vendor {
    port: u16,
    checks: AtomicU32,
    downloads: AtomicU32,
    /// Downloads the client gave up.
    dropped: AtomicU32,
    /// The published hash belongs to another file.
    wrong: AtomicBool,
    hold: watch::Sender<bool>,
}

impl Vendor {
    async fn start() -> Arc<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let vendor = Arc::new(Self {
            port: listener.local_addr().unwrap().port(),
            checks: AtomicU32::new(0),
            downloads: AtomicU32::new(0),
            dropped: AtomicU32::new(0),
            wrong: AtomicBool::new(false),
            hold: watch::channel(false).0,
        });
        let serving = Arc::clone(&vendor);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let vendor = Arc::clone(&serving);
                tokio::spawn(async move { vendor.answer(stream).await });
            }
        });
        vendor
    }

    async fn answer(&self, mut stream: TcpStream) {
        let mut head = Vec::new();
        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
            match stream.read_buf(&mut head).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
        }
        let page = head.starts_with(b"GET /v ");
        let body = if page {
            self.checks.fetch_add(1, Ordering::SeqCst);
            let of: &[u8] = if self.wrong.load(Ordering::SeqCst) {
                b"another file"
            } else {
                PACKAGE
            };
            let url = format!("http://127.0.0.1:{}/game-1.5.zip", self.port);
            json!({ "v": "1.5", "url": url, "hash": hex(&Sha256::digest(of)) })
                .to_string()
                .into_bytes()
        } else {
            self.downloads.fetch_add(1, Ordering::SeqCst);
            PACKAGE.to_vec()
        };
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let (first, rest) = body.split_at(body.len() / 2);
        let _ = stream.write_all(head.as_bytes()).await;
        let _ = stream.write_all(first).await;
        let mut gate = self.hold.subscribe();
        let mut nothing = [0_u8; 1];
        tokio::select! {
            _ = gate.wait_for(|held| page || !held) => {}
            _ = stream.read(&mut nothing) => {
                self.dropped.fetch_add(1, Ordering::SeqCst);
                return;
            }
        }
        let _ = stream.write_all(rest).await;
        let _ = stream.shutdown().await;
    }

    /// Checks and downloads asked so far.
    fn asked(&self) -> (u32, u32) {
        (
            self.checks.load(Ordering::SeqCst),
            self.downloads.load(Ordering::SeqCst),
        )
    }
}

/// Polls `look` until it finds something.
async fn until<T>(what: &str, look: impl AsyncFn() -> Option<T>) -> T {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        if let Some(found) = look().await {
            return found;
        }
        assert!(tokio::time::Instant::now() < deadline, "waited for {what}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

/// A game whose check downloads from a vendor, the servers feature and a connected host.
struct Rig {
    db: Db,
    world: World,
    settings: Arc<Settings>,
    vendor: Arc<Vendor>,
    woven: FakeWoven,
    host: String,
    listener: gw_server::woven::listener::ListenerHandle,
}

impl Rig {
    async fn new(db: Db) -> Self {
        Self::stopped_by(db, None).await
    }

    /// With the servers feature stopping when `stop` fires.
    async fn stopped_by(db: Db, stop: Option<CancellationToken>) -> Self {
        let (mut world, settings) = rig(db.clone()).await;
        set_setting(&world, "net.allowed_private_hosts", json!(["127.0.0.1"])).await;
        let (games, profiles) = (
            SqlGameRepo::new(db.clone()),
            SqlProfileRepo::new(db.clone()),
        );
        let definition = json!({
            "schema_version": 1,
            "launch": [{ "key": "server", "executable": "server" }]
        });
        db.tx(move |tx| {
            Box::pin(async move {
                games
                    .create_in(tx, &game_row(GAME, "waited-for", "manual"))
                    .await?;
                profiles
                    .create_in(tx, &profile_row(GAME, "default", &definition))
                    .await
            })
        })
        .await
        .unwrap();
        let mut state = world.app.state.clone();
        if let Some(stop) = stop {
            state.shutdown = stop;
        }
        let whole = world.app.state.shutdown.clone();
        world.app.state = gw_server::servers::start(state).unwrap();
        world.app.state.shutdown = whole;
        let vendor = Vendor::start().await;
        let (port, listener) = serve(&world).await;
        let identity = Identity::enroll(&world, 61).await;
        let woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
        let this = Self {
            db,
            world,
            settings,
            vendor,
            woven,
            host: identity.host_id.clone(),
            listener,
        };
        this.set_check(true, true).await;
        this
    }

    async fn end(self) {
        stop(&self.world, self.listener).await;
    }

    async fn send(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        send(&self.world, Who::Admin, method, path, body).await
    }

    async fn set_check(&self, enabled: bool, auto_fetch: bool) {
        let at = format!("http://127.0.0.1:{}", self.vendor.port);
        let check = json!({
            "enabled": enabled,
            "auto_fetch": auto_fetch,
            "allowed_download_hosts": ["127.0.0.1"],
            "config": {
                "url": format!("{at}/v"),
                "version_selector": "$.v",
                "download_url_selector": "$.url",
                "hash_selector": "$.hash",
            },
        });
        let path = format!("/api/v1/games/{GAME}/version-check");
        let (status, body) = self.send(Method::PUT, &path, Some(check)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    /// Create a server; returns its id and that of its install.
    async fn create(&self, name: &str) -> (String, String) {
        let body = json!({ "name": name, "host_id": self.host, "game_id": GAME });
        let (status, body) = self.send(Method::POST, SERVERS, Some(body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        (text(&body["server"]["id"]), text(&body["activity_id"]))
    }

    async fn activity(&self, id: &str) -> Value {
        let path = format!("/api/v1/activity/{id}");
        let (status, body) = self.send(Method::GET, &path, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    async fn reaches(&self, id: &str, state: &str) -> Value {
        until(&format!("the install to be {state}"), async || {
            Some(self.activity(id).await).filter(|activity| activity["state"] == state)
        })
        .await
    }

    async fn waits(&self) -> Vec<InstallWaitRow> {
        SqlInstallWaitRepo::new(self.db.clone())
            .list()
            .await
            .unwrap()
    }

    async fn downloading(&self, times: u32) {
        until("the download", async || {
            (self.vendor.asked().1 == times).then_some(())
        })
        .await;
    }

    /// The next command that is no desired state, launch value or configuration, acknowledged as done.
    async fn next(&mut self) -> Command {
        loop {
            let command = self.woven.command().await;
            self.woven.ack(command.command_id).await;
            self.woven
                .result(command.command_id, Outcome::Succeeded)
                .await;
            if !matches!(
                command.kind,
                CommandKind::DesiredStateSync { .. } | CommandKind::LaunchValuesSet { .. }
            ) {
                return command;
            }
        }
    }

    /// The next command is install `id` with a plan; returns the file it names.
    async fn installs(&mut self, id: &str) -> String {
        let command = self.next().await;
        assert_eq!(command.command_id.to_string(), id);
        let CommandKind::ServerInstall {
            manual: Some(plan), ..
        } = command.kind
        else {
            panic!("an install with a plan: {command:?}");
        };
        let ArtifactSource::ServerFile { file_id } = plan.artifact.source else {
            panic!("a file of the server: {plan:?}");
        };
        file_id.to_string()
    }

    /// Nothing is left of a download that was given up.
    async fn nothing_arrived(&self) {
        assert_eq!(files(&self.world, GAME).await.len(), 0);
        let incoming = self.world.app.dir.path().join("files").join(".incoming");
        until("the temporary file to go", async || {
            (std::fs::read_dir(&incoming).unwrap().count() == 0).then_some(())
        })
        .await;
    }
}

/// The check of [`GAME`] ran at `at`.
async fn checked_at(db: &Db, at: String) {
    let repo = SqlGameFileRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { repo.record_check_in(tx, GAME, &at, "").await }))
        .await
        .unwrap();
}

/// The time limit of every waiting install has passed.
async fn run_out(db: &Db) {
    let sql = "UPDATE install_waits SET wait_until = '2020-01-01T00:00:00.000Z'";
    match db {
        Db::Sqlite(p) => drop(sqlx::raw_sql(sql).execute(&p.writer).await.unwrap()),
        Db::Postgres(p) => drop(sqlx::raw_sql(sql).execute(&p.pool).await.unwrap()),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_asked_or_announced_without_a_server() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db.clone()).await;
        let hourly = job(&rig.world, Arc::clone(&rig.settings));
        let path = format!("/api/v1/games/{GAME}/version-check");
        assert!(run(&hourly).await.contains("0 checked, 0 new versions"));
        assert_eq!(rig.vendor.asked(), (0, 0));
        let (_, check) = rig.send(Method::GET, &path, None).await;
        assert_eq!(check["has_server"], false);
        assert_eq!(check["last_checked_at"], Value::Null);
        let notes = "/api/v1/notifications";
        let (_, shown) = rig.send(Method::GET, notes, None).await;
        assert!(!shown.to_string().contains("is available"), "{shown}");

        // A test of the setup reads the version and stores nothing.
        let setup = json!({
            "enabled": true, "auto_fetch": true,
            "allowed_download_hosts": check["allowed_download_hosts"],
            "config": check["config"],
        });
        let (status, tested) = rig
            .send(Method::POST, &format!("{path}/test"), Some(setup))
            .await;
        assert_eq!(status, StatusCode::OK, "{tested}");
        assert_eq!(tested["version"], "1.5");
        assert_eq!(rig.vendor.asked(), (1, 0));
        assert_eq!(files(&rig.world, GAME).await.len(), 0);

        // A server that was never installed by this feature counts too, also a stopped one.
        insert_server(&db, GAME, &rig.host, &rig.world.admin.0.id).await;
        assert!(run(&hourly).await.contains("1 checked, 1 new versions"));
        assert_eq!(rig.vendor.asked(), (2, 1));
        let (_, check) = rig.send(Method::GET, &path, None).await;
        assert_eq!(check["has_server"], true);
        rig.end().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_download_serves_every_waiting_install() {
    with_each_backend(|db, _| async move {
        let mut rig = Rig::new(db.clone()).await;
        rig.vendor.hold.send_replace(true);
        let (first, install) = rig.create("First").await;
        rig.downloading(1).await;
        let shown = until("the progress of the download", async || {
            Some(rig.activity(&install).await).filter(|a| a["percent"].as_i64() > Some(0))
        })
        .await;
        assert_eq!(shown["state"], "queued");
        assert_eq!(shown["phase"], "downloading_game_file");
        let (_, second) = rig.create("Second").await;
        // It shows the progress of the running download as soon as that is looked at again.
        let phase = rig.activity(&second).await["phase"].clone();
        assert!(
            phase == "waiting_for_game_file" || phase == "downloading_game_file",
            "{phase}"
        );
        let (_, open) = rig
            .send(Method::GET, "/api/v1/activity?filter%5Bstate%5D=open", None)
            .await;
        for id in [&install, &second] {
            assert!(open.to_string().contains(id.as_str()), "{open}");
        }

        // While it waits, the server takes no second install or update, and a start lines up.
        for action in ["install", "update"] {
            let path = format!("{SERVERS}/{first}/{action}");
            let (status, refused) = rig.send(Method::POST, &path, Some(json!({}))).await;
            assert_eq!(status, StatusCode::CONFLICT, "{refused}");
            assert_eq!(refused["code"], "install_waiting");
        }
        let path = format!("{SERVERS}/{first}/start");
        let (status, start) = rig.send(Method::POST, &path, Some(json!({}))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{start}");
        // The hourly job finds the game being checked.
        let message = run(&job(&rig.world, Arc::clone(&rig.settings))).await;
        assert!(message.contains("0 checked"), "{message}");
        assert_eq!(rig.vendor.asked(), (1, 1));

        rig.vendor.hold.send_replace(false);
        let mut installed = Vec::new();
        while installed.len() < 3 {
            installed.push(rig.next().await);
        }
        let order: Vec<&str> = installed.iter().map(|c| c.kind.name()).collect();
        let place = |id: &str| {
            installed
                .iter()
                .position(|command| command.command_id.to_string() == id)
                .unwrap()
        };
        let started = order
            .iter()
            .position(|name| *name == "server_start")
            .unwrap();
        assert!(place(&install) < started, "{order:?}");
        assert!(place(&second) < 3, "{order:?}");
        let current = files(&rig.world, GAME).await;
        assert_eq!(current.len(), 1);
        for command in &installed {
            if let CommandKind::ServerInstall { manual, .. } = &command.kind {
                let plan = manual.as_ref().expect("a plan");
                let ArtifactSource::ServerFile { file_id } = &plan.artifact.source else {
                    panic!("a file of the server: {plan:?}");
                };
                assert_eq!(file_id.to_string(), current[0]["id"]);
            }
        }
        rig.reaches(&install, "succeeded").await;
        assert_eq!(rig.waits().await.len(), 0);
        assert_eq!(rig.vendor.asked(), (1, 1));
        rig.end().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_download_ends_every_waiting_install_and_can_be_repeated() {
    with_each_backend(|db, _| async move {
        let mut rig = Rig::new(db).await;
        rig.vendor.wrong.store(true, Ordering::SeqCst);
        rig.vendor.hold.send_replace(true);
        let (server, install) = rig.create("First").await;
        rig.downloading(1).await;
        let (_, second) = rig.create("Second").await;
        rig.vendor.hold.send_replace(false);
        for id in [&install, &second] {
            let failed = rig.reaches(id, "failed").await;
            assert_eq!(failed["error_code"], "game_file_failed");
            let text = failed["message"].as_str().unwrap();
            assert!(!text.contains("127.0.0.1") && !text.contains("hash"));
        }
        assert_eq!(rig.vendor.asked(), (1, 1));
        rig.nothing_arrived().await;

        rig.vendor.wrong.store(false, Ordering::SeqCst);
        let path = format!("{SERVERS}/{server}/install");
        let (status, again) = rig.send(Method::POST, &path, Some(json!({}))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{again}");
        let id = again["activity_id"].as_str().unwrap().to_owned();
        rig.installs(&id).await;
        rig.end().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_goes_on_after_a_restart() {
    with_each_backend(|db, _| async move {
        let before = CancellationToken::new();
        let mut rig = Rig::stopped_by(db, Some(before.clone())).await;
        rig.vendor.hold.send_replace(true);
        let (_, install) = rig.create("Restarted").await;
        rig.downloading(1).await;
        before.cancel();
        until("the download to stop", async || {
            (rig.vendor.dropped.load(Ordering::SeqCst) == 1).then_some(())
        })
        .await;
        assert_eq!(rig.activity(&install).await["state"], "queued");
        assert_eq!(rig.waits().await.len(), 1);

        rig.vendor.hold.send_replace(false);
        rig.world.app.state = gw_server::servers::start(rig.world.app.state.clone()).unwrap();
        rig.installs(&install).await;
        assert_eq!(rig.vendor.asked(), (2, 2));
        rig.end().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_canceled_wait_is_never_sent() {
    with_each_backend(|db, _| async move {
        let mut rig = Rig::new(db).await;
        rig.vendor.hold.send_replace(true);
        let (server, install) = rig.create("Canceled").await;
        rig.downloading(1).await;
        let path = format!("/api/v1/activity/{install}/cancel");
        let (status, body) = rig.send(Method::POST, &path, None).await;
        assert!(status.is_success(), "{body}");
        rig.reaches(&install, "canceled").await;
        assert_eq!(rig.waits().await.len(), 0);

        // The server is still there, so its file arrives, and the next install needs no wait.
        rig.vendor.hold.send_replace(false);
        until("the file", async || {
            (files(&rig.world, GAME).await.len() == 1).then_some(())
        })
        .await;
        let path = format!("{SERVERS}/{server}/install");
        let (status, again) = rig.send(Method::POST, &path, Some(json!({}))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{again}");
        let id = again["activity_id"].as_str().unwrap().to_owned();
        rig.installs(&id).await;
        assert_eq!(rig.vendor.asked(), (1, 1));
        rig.end().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_the_last_server_stops_the_download_and_refunds_it() {
    with_each_backend(|db, _| async move {
        let mut rig = Rig::new(db).await;
        set_setting(&rig.world, "currency.enabled", json!(true)).await;
        set_setting(&rig.world, "currency.charge_own_hosts", json!(true)).await;
        let balance = async |rig: &Rig| {
            let (_, body) = rig.send(Method::GET, "/api/v1/me/currency", None).await;
            body["balance"].as_i64().unwrap()
        };
        let had = balance(&rig).await;
        rig.vendor.hold.send_replace(true);
        let (server, install) = rig.create("Deleted").await;
        let paid = balance(&rig).await;
        assert!(paid < had, "{paid} of {had}");
        rig.downloading(1).await;
        let path = format!("{SERVERS}/{server}");
        let (status, body) = rig.send(Method::DELETE, &path, None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        rig.reaches(&install, "canceled").await;
        until("the download to stop", async || {
            (rig.vendor.dropped.load(Ordering::SeqCst) == 1).then_some(())
        })
        .await;
        rig.nothing_arrived().await;

        // The uninstall does not line up behind the install.
        assert_eq!(rig.next().await.kind.name(), "server_stop");
        assert_eq!(rig.next().await.kind.name(), "server_uninstall");
        until("the refund", async || {
            (balance(&rig).await == had).then_some(())
        })
        .await;
        let (status, _) = rig.send(Method::GET, &path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(
            run(&job(&rig.world, Arc::clone(&rig.settings)))
                .await
                .contains("0 checked")
        );
        assert_eq!(rig.vendor.asked(), (1, 1));
        rig.end().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_switched_off_check_ends_the_wait_and_an_upload_fulfills_it() {
    with_each_backend(|db, _| async move {
        let mut rig = Rig::new(db.clone()).await;
        rig.vendor.hold.send_replace(true);
        let (server, install) = rig.create("Switched off").await;
        rig.downloading(1).await;
        rig.set_check(false, true).await;
        let failed = rig.reaches(&install, "failed").await;
        assert_eq!(failed["error_code"], "version_check_off");
        until("the download to stop", async || {
            (rig.vendor.dropped.load(Ordering::SeqCst) == 1).then_some(())
        })
        .await;
        rig.nothing_arrived().await;

        // Without a check that downloads, nothing is created or stored.
        for (enabled, auto_fetch) in [(false, true), (true, false)] {
            rig.set_check(enabled, auto_fetch).await;
            let body = json!({ "name": "Refused", "host_id": rig.host, "game_id": GAME });
            let (status, refused) = rig.send(Method::POST, SERVERS, Some(body)).await;
            assert_eq!(status, StatusCode::CONFLICT, "{refused}");
            assert_eq!(refused["code"], "no_game_file");
        }
        assert_eq!(rig.waits().await.len(), 0);

        rig.set_check(true, true).await;
        let path = format!("{SERVERS}/{server}/install");
        let (_, again) = rig.send(Method::POST, &path, Some(json!({}))).await;
        let id = again["activity_id"].as_str().unwrap().to_owned();
        rig.downloading(2).await;
        let uploaded = add_game_file(&db, GAME).await;
        assert_eq!(rig.installs(&id).await, uploaded.id);
        rig.end().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_file_is_checked_first_and_used_when_no_newer_one_comes() {
    with_each_backend(|db, _| async move {
        let mut rig = Rig::new(db.clone()).await;
        let old = add_game_file(&db, GAME).await;

        // Checked an hour ago: no wait and no request.
        let ago = |hours| timestamp(now() - time::Duration::hours(hours));
        checked_at(&db, ago(1)).await;
        let (_, install) = rig.create("Fresh").await;
        assert_eq!(rig.installs(&install).await, old.id);
        assert_eq!(rig.vendor.asked(), (0, 0));

        // A failed check falls back at once.
        checked_at(&db, ago(25)).await;
        rig.vendor.wrong.store(true, Ordering::SeqCst);
        let (_, install) = rig.create("Failed").await;
        assert_eq!(rig.installs(&install).await, old.id);
        assert_eq!(rig.vendor.asked(), (1, 1));

        // So does one that takes too long.
        checked_at(&db, ago(25)).await;
        rig.vendor.wrong.store(false, Ordering::SeqCst);
        rig.vendor.hold.send_replace(true);
        let (_, install) = rig.create("Slow").await;
        rig.downloading(2).await;
        assert!(rig.waits().await.iter().all(|wait| wait.has_file));
        run_out(&db).await;
        assert_eq!(rig.installs(&install).await, old.id);

        // The newer file is used when it comes in time.
        let (_, install) = rig.create("Newest").await;
        rig.vendor.hold.send_replace(false);
        let newest = rig.installs(&install).await;
        assert_ne!(newest, old.id);
        assert_eq!(rig.vendor.asked(), (2, 2));
        rig.end().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_that_runs_out_fails() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db.clone()).await;
        rig.vendor.hold.send_replace(true);
        let (_, install) = rig.create("Too slow").await;
        rig.downloading(1).await;
        run_out(&db).await;
        let failed = rig.reaches(&install, "failed").await;
        assert_eq!(failed["error_code"], "game_file_timeout");
        rig.end().await;
    })
    .await;
}

/// An uploaded file of `version` for `os` that is current or not.
async fn upload(db: &Db, version: &str, os: &str, is_current: bool) -> String {
    let change = |file: &mut GameFileRow| {
        version.clone_into(&mut file.version);
        os.clone_into(&mut file.os);
        file.is_current = is_current;
    };
    add_file(db, GAME, change).await.id
}

#[tokio::test(flavor = "multi_thread")]
async fn an_uploaded_file_that_nobody_chose_serves_the_first_install() {
    with_each_backend(|db, _| async move {
        let mut rig = Rig::new(db.clone()).await;
        // The newest version is here already, so nothing is downloaded.
        let uploaded = upload(&db, "1.5", "", false).await;
        let (_, install) = rig.create("First").await;
        assert_eq!(rig.installs(&install).await, uploaded);
        assert_eq!(rig.vendor.asked(), (1, 0));
        let listed = files(&rig.world, GAME).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["is_current"], true);
        rig.end().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_older_file_that_somebody_chose_stays_the_current_one() {
    with_each_backend(|db, _| async move {
        let mut rig = Rig::new(db.clone()).await;
        let chosen = upload(&db, "1.0", "linux", true).await;
        let newest = upload(&db, "1.5", "", false).await;
        let current = async || {
            let listed = files(&rig.world, GAME).await;
            let current = listed.iter().filter(|file| file["is_current"] == true);
            let ids = current.map(|file| file["id"].as_str().unwrap().to_owned());
            ids.collect::<BTreeSet<_>>()
        };
        let (_, install) = rig.create("First").await;
        // The game had no file for Windows, and the one for Linux stays.
        until("the file for Windows", async || {
            (current().await == BTreeSet::from([chosen.clone(), newest.clone()])).then_some(())
        })
        .await;
        assert_eq!(rig.installs(&install).await, chosen);

        // One file for every system that somebody chose stays the only one.
        let all = upload(&db, "1.1", "", false).await;
        let (repo, id) = (SqlGameFileRepo::new(db.clone()), all.clone());
        db.tx(move |tx| Box::pin(async move { repo.set_current_in(tx, GAME, &id).await }))
            .await
            .unwrap();
        checked_at(&db, timestamp(now() - time::Duration::hours(25))).await;
        let (_, install) = rig.create("Second").await;
        assert_eq!(rig.installs(&install).await, all);
        let listed = files(&rig.world, GAME).await;
        let current = listed.iter().filter(|file| file["is_current"] == true);
        assert_eq!(current.map(|file| &file["id"]).collect::<Vec<_>>(), [&all]);
        assert_eq!(rig.vendor.asked(), (2, 0));
        rig.end().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_replaced_while_the_install_is_planned_is_not_sent() {
    with_each_backend(|db, _| async move {
        let mut rig = Rig::new(db.clone()).await;
        let (planned, go) = (oneshot::channel(), oneshot::channel());
        let waits = &rig.world.app.state.servers.as_ref().unwrap().install_waits;
        *waits.planned.lock().unwrap() = Some((planned.0, go.1));
        let (_, install) = rig.create("First").await;
        planned.1.await.unwrap();
        // The plan names the download, and then somebody uploads another file and chooses it.
        let old = files(&rig.world, GAME).await[0]["id"].clone();
        let (repo, now) = (
            SqlGameFileRepo::new(db.clone()),
            upload(&db, "2.0", "", false).await,
        );
        let id = now.clone();
        db.tx(move |tx| Box::pin(async move { repo.set_current_in(tx, GAME, &id).await }))
            .await
            .unwrap();
        assert_eq!(rig.waits().await.len(), 1, "nothing was sent yet");
        go.0.send(()).unwrap();
        let sent = rig.installs(&install).await;
        assert_eq!(sent, now);
        assert_ne!(old, *sent);
        rig.reaches(&install, "succeeded").await;
        rig.end().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_downloaded_before_the_license_is_accepted() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db.clone()).await;
        let server = insert_server(&db, GAME, &rig.host, &rig.world.admin.0.id).await;
        let repo = SqlGameLicenseRepo::new(db.clone());
        db.tx(move |tx| {
            Box::pin(async move {
                repo.set_in(tx, GAME, Some("https://example.com/eula"))
                    .await
            })
        })
        .await
        .unwrap();
        for action in ["install", "update"] {
            let path = format!("{SERVERS}/{server}/{action}");
            let (status, refused) = rig.send(Method::POST, &path, Some(json!({}))).await;
            assert_eq!(status, StatusCode::CONFLICT, "{refused}");
            assert_eq!(refused["code"], "acceptance_required", "{refused}");
        }
        assert_eq!(rig.waits().await.len(), 0);
        assert_eq!(rig.vendor.asked(), (0, 0));
        rig.end().await;
    })
    .await;
}
