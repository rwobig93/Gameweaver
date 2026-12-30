//! Scheduled server tasks: permissions per action, daily schedules across DST changes, warnings
//! ahead of the action, overlap and missed-run handling, creators losing permissions and the
//! log cleanup. Time never passes by itself: every dispatcher pass is given its instant.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::assert_is_empty)]

use crate::{auth_support, authz, harness, woven_session, woven_support};

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use auth_support::Call;
use authz::{Who, World};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::commands::{CommandRepo, Finish, RESULT_FROM, SUCCEEDED, SqlCommandRepo};
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::grants::{GrantRepo, SqlGrantRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_db::repo::server_schedules::{ServerScheduleRepo, ServerScheduleRunRow};
use gw_protocol::command::{Command, CommandKind};
use gw_protocol::envelope::Body as Frame;
use gw_protocol::event::{CommandResult, Outcome, ResultData};
use gw_protocol::files::{DirEntry, FileKind};
use gw_server::jobs::Clock;
use gw_server::rbac::Level;
use gw_server::servers::schedules::ScheduleService;
use harness::with_each_backend;
use jiff::Timestamp;
use serde_json::{Value, json};
use uuid::Uuid;
use woven_session::{FakeWoven, Identity, hello, serve, stop};
use woven_support::rig;

const GAME: &str = "00000000-0000-7000-8000-0000000000dd";
const OLD: &str = "2020-01-01T00:00:00.000Z";

/// A clock that stands where the test puts it.
#[derive(Debug)]
struct Fixed(Mutex<Timestamp>);

impl Clock for Fixed {
    fn now(&self) -> Timestamp {
        *self.0.lock().unwrap()
    }
}

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn game_row() -> GameRow {
    GameRow {
        id: GAME.to_owned(),
        name: "Schedule Game".into(),
        slug: "schedule-game".into(),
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

fn profile_row(id: &str, kind: &str, definition: &Value) -> ProfileRow {
    ProfileRow {
        id: id.to_owned(),
        game_id: GAME.to_owned(),
        kind: kind.to_owned(),
        name: format!("{kind} {}", &id[..8]),
        owner_id: None,
        allow_auto_delete: false,
        origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
        review_required: false,
        definition_json: definition.to_string(),
        schema_version: 1,
        version: 1,
        created_at: OLD.into(),
        updated_at: OLD.into(),
    }
}

fn server_row(id: &str, host: &str, owner: &str, actual: &str) -> GameServerRow {
    GameServerRow {
        id: id.to_owned(),
        name: format!("server {}", &id[..8]),
        owner_id: Some(owner.to_owned()),
        host_id: host.to_owned(),
        game_id: GAME.to_owned(),
        override_profile_id: gw_db::new_id(),
        shared_profile_id: None,
        desired_state: "stopped".into(),
        actual_state: actual.into(),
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
        game_token_secret_id: None,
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
    let profile = profile_row(
        &row.override_profile_id,
        "server",
        &json!({"schema_version": 1}),
    );
    db.tx(move |tx| {
        Box::pin(async move {
            profiles.create_in(tx, &profile).await?;
            servers.create_in(tx, &row).await
        })
    })
    .await
    .unwrap();
}

/// Resources of the game: a log directory and a save directory.
fn definition() -> Value {
    json!({
        "schema_version": 1,
        "resources": [
            { "key": "logs", "kind": "log_path_root", "content": "ignore",
              "path_linux": "logs", "path_windows": "logs" },
            { "key": "world", "kind": "save_path_root", "content": "binary",
              "path_linux": "world", "path_windows": "world" }
        ]
    })
}

struct Rig {
    world: World,
    db: Db,
    clock: Arc<Fixed>,
}

impl Rig {
    async fn new(db: Db, now: &str) -> Self {
        let (mut world, _) = rig(db.clone()).await;
        let games = SqlGameRepo::new(db.clone());
        let profiles = SqlProfileRepo::new(db.clone());
        let default = profile_row(&gw_db::new_id(), "default", &definition());
        db.tx(move |tx| {
            Box::pin(async move {
                games.create_in(tx, &game_row()).await?;
                profiles.create_in(tx, &default).await
            })
        })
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
            insert_server(&db, server_row(&id, &host, &owner, "stopped")).await;
        }
        world.app.state = gw_server::servers::start(world.app.state.clone()).unwrap();
        let clock = Arc::new(Fixed(Mutex::new(at(now))));
        let rig = Self { world, db, clock };
        rig.schedules().use_clock(rig.clock.clone());
        rig
    }

    fn schedules(&self) -> Arc<ScheduleService> {
        Arc::clone(
            self.world
                .app
                .state
                .servers()
                .unwrap()
                .schedules
                .get()
                .unwrap(),
        )
    }

    async fn send(
        &self,
        who: Who,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut call = Call::new(method, path).ip(86);
        if let Some(body) = body {
            call = call.json(body);
        }
        if let Some(cookie) = self.world.session_for(who).await {
            call = call.cookie(&cookie);
        }
        let reply = self.world.app.send(call.build()).await;
        (reply.status, reply.body)
    }

    /// Create a schedule as `who` on `server`.
    async fn create(&self, who: Who, server: &str, body: Value) -> (StatusCode, Value) {
        self.send(
            who,
            Method::POST,
            &format!("/api/v1/servers/{server}/schedules"),
            Some(body),
        )
        .await
    }

    /// One dispatcher pass at `instant`.
    async fn tick(&self, instant: &str) -> gw_server::servers::schedules::TickReport {
        let servers = self.world.app.state.servers().unwrap();
        self.schedules().tick(servers, at(instant)).await.unwrap()
    }

    async fn runs(&self, schedule: &str) -> Vec<ServerScheduleRunRow> {
        let mut runs = self.schedules().repo().runs(schedule, 100).await.unwrap();
        runs.reverse();
        runs
    }

    /// Finish every command a scheduled run waits for, as a host would.
    async fn finish_commands(&self) {
        let commands = SqlCommandRepo::new(self.db.clone());
        for run in self.schedules().repo().running().await.unwrap() {
            let Some(id) = run.command_id else { continue };
            let finish = Finish {
                state: SUCCEEDED,
                at: "2027-01-01T00:00:00.000Z".into(),
                error_code: None,
                message: None,
                result_json: None,
                completed_after_expiry: false,
            };
            let repo = commands.clone();
            self.db
                .tx(move |tx| {
                    Box::pin(async move {
                        repo.finish_in(tx, &id, RESULT_FROM, &finish)
                            .await
                            .map(|_| ())
                    })
                })
                .await
                .unwrap();
        }
    }

    async fn command_kinds(&self, host: &str) -> Vec<(String, CommandKind)> {
        let repo = SqlCommandRepo::new(self.db.clone());
        let mut found = Vec::new();
        for kind in [
            "console_input",
            "rcon_command",
            "server_restart",
            "file_delete",
        ] {
            for row in repo.open_of_kind(host, kind).await.unwrap() {
                found.push((
                    row.id.clone(),
                    serde_json::from_str(&row.payload_json).unwrap(),
                ));
            }
        }
        found.sort_by(|a, b| a.0.cmp(&b.0));
        found
    }
}

fn restart_body(name: &str, kind: &str, schedule: &str, tz: &str) -> Value {
    json!({
        "name": name, "kind": kind, "schedule": schedule, "tz": tz, "action": "restart"
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_schedule_needs_the_verbs_of_its_action() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let rig = Rig::new(db, "2027-01-10T00:00:00Z").await;
            let own = rig.world.entities.server_own.clone();
            let list = format!("/api/v1/servers/{own}/schedules");
            let edit = Who::Granted(Level::Edit);

            let actions = [
                ("restart", json!({})),
                ("command", json!({"line": "save-all"})),
                ("rcon", json!({"command": "list"})),
                ("backup", json!({})),
                ("update", json!({"validate": true})),
                (
                    "cleanup",
                    json!({"root": "logs", "globs": ["*.log"], "older_than_days": 7}),
                ),
            ];
            let mut ids = Vec::new();
            for (action, params) in &actions {
                let body = json!({
                    "name": format!("{action} task"), "kind": "cron", "schedule": "0 4 * * *",
                    "tz": "Europe/Berlin", "action": action, "params": params
                });
                // Holding only start or only stop is not enough to restart.
                for partial in [Level::Start, Level::Stop] {
                    let (status, reply) =
                        rig.create(Who::Granted(partial), &own, body.clone()).await;
                    assert!(
                        matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
                        "{partial:?} {action}: {status} {reply}"
                    );
                    assert_ne!(status, StatusCode::CREATED);
                }
                let (status, reply) = rig.create(edit, &own, body).await;
                assert_eq!(status, StatusCode::CREATED, "{action}: {reply}");
                assert_eq!(reply["params"], *params);
                ids.push(reply["id"].as_str().unwrap().to_owned());
            }

            // Viewers see the schedules but not what they do; nobody else sees them at all.
            let (status, reply) = rig
                .send(Who::Granted(Level::View), Method::GET, &list, None)
                .await;
            assert_eq!(status, StatusCode::OK, "{reply}");
            let items = reply["items"].as_array().unwrap();
            assert_eq!(items.len(), actions.len());
            assert!(items.iter().all(|i| i["params"].is_null()));
            assert!(items.iter().all(|i| i["warn_command_template"].is_null()));
            let (_, reply) = rig.send(Who::Owner, Method::GET, &list, None).await;
            assert!(
                reply["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|i| !i["params"].is_null())
            );
            let (status, _) = rig.send(Who::Unrelated, Method::GET, &list, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            let (status, _) = rig.send(Who::Anonymous, Method::GET, &list, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            let (status, _) = rig
                .create(
                    Who::Granted(Level::View),
                    &own,
                    restart_body("x", "cron", "0 4 * * *", "UTC"),
                )
                .await;
            assert_eq!(status, StatusCode::FORBIDDEN);

            // Changing, running and deleting need the verbs too.
            let one = format!("{list}/{}", ids[0]);
            let (status, _) = rig
                .send(
                    Who::Granted(Level::Start),
                    Method::PUT,
                    &one,
                    Some(restart_body("renamed", "cron", "0 5 * * *", "UTC")),
                )
                .await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            let (status, _) = rig
                .send(
                    Who::Granted(Level::Stop),
                    Method::POST,
                    &format!("{one}/run"),
                    None,
                )
                .await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            let (status, _) = rig
                .send(Who::Granted(Level::Start), Method::DELETE, &one, None)
                .await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            // A schedule is addressed through its own server only.
            let other = rig.world.entities.server_other.clone();
            let (status, _) = rig
                .send(
                    Who::Admin,
                    Method::GET,
                    &format!("/api/v1/servers/{other}/schedules/{}", ids[0]),
                    None,
                )
                .await;
            assert_eq!(status, StatusCode::NOT_FOUND);

            let (status, reply) = rig
                .send(
                    edit,
                    Method::PUT,
                    &one,
                    Some(restart_body("renamed", "daily_at", "05:30", "Asia/Tokyo")),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{reply}");
            assert_eq!(reply["name"], "renamed");
            assert_eq!(reply["run_as"], json!(rig.world.levels[&Level::Edit].0.id));
            assert_eq!(reply["next_run_at"], "2027-01-10T20:30:00.000Z");
            let (status, _) = rig.send(edit, Method::DELETE, &one, None).await;
            assert_eq!(status, StatusCode::NO_CONTENT);
            let (status, _) = rig.send(edit, Method::GET, &one, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND);

            let audited = rig.world.app.audit.actions();
            for action in [
                "server.schedule.create",
                "server.schedule.update",
                "server.schedule.delete",
            ] {
                assert!(
                    audited.contains(&action),
                    "{action} not audited: {audited:?}"
                );
            }
            rig.world.app.state.shutdown.cancel();
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn schedules_are_validated() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let rig = Rig::new(db, "2027-01-10T00:00:00Z").await;
            let own = rig.world.entities.server_own.clone();
            let base = json!({
                "name": "task", "kind": "cron", "schedule": "0 4 * * *", "tz": "UTC",
                "action": "command", "params": {"line": "save-all"}
            });
            let with = |key: &str, value: Value| {
                let mut body = base.clone();
                body[key] = value;
                body
            };
            let bad = [
                with("schedule", json!("not cron")),
                with("schedule", json!("* * * * * *")),
                with("kind", json!("every")),
                with("tz", json!("Mars/Olympus")),
                with("name", json!("")),
                with("action", json!("kill")),
                with("params", json!({"line": "say a\nstop"})),
                with("params", json!({"line": "x", "extra": 1})),
                with("warn_before_secs", json!(4000)),
                with("warn_before_secs", json!(60)),
                with("missed_policy", json!("always")),
                with("warn_via", json!("smoke")),
                // Restarts cannot run every minute.
                json!({"name": "t", "kind": "cron", "schedule": "* * * * *", "tz": "UTC", "action": "restart"}),
                json!({"name": "t", "kind": "daily_at", "schedule": "25:00", "tz": "UTC", "action": "restart"}),
                json!({"name": "t", "kind": "cron", "schedule": "0 4 * * *", "tz": "UTC", "action": "cleanup",
                       "params": {"root": "logs", "globs": ["../*"], "older_than_days": 3}}),
                json!({"name": "t", "kind": "cron", "schedule": "0 4 * * *", "tz": "UTC", "action": "restart",
                       "warn_before_secs": 60, "warn_command_template": "say a\nstop"}),
            ];
            for body in bad {
                let (status, reply) = rig.create(Who::Owner, &own, body.clone()).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {reply}");
            }
            let (status, _) = rig.create(Who::Owner, &own, base.clone()).await;
            assert_eq!(status, StatusCode::CREATED);

            // The zone defaults to the server's and is stored explicitly.
            let mut no_tz = base.clone();
            no_tz.as_object_mut().unwrap().remove("tz");
            let (status, reply) = rig.create(Who::Owner, &own, no_tz).await;
            assert_eq!(status, StatusCode::CREATED, "{reply}");
            assert!(!reply["tz"].as_str().unwrap().is_empty());

            // A server has a bounded number of schedules.
            let mut last = StatusCode::CREATED;
            for _ in 0..25 {
                (last, _) = rig.create(Who::Owner, &own, base.clone()).await;
                if last != StatusCode::CREATED {
                    break;
                }
            }
            assert_eq!(last, StatusCode::CONFLICT);

            // The preview shows the next runs in the asked zone.
            let (status, reply) = rig
                .send(
                    Who::Granted(Level::View),
                    Method::POST,
                    &format!("/api/v1/servers/{own}/schedule-preview"),
                    Some(json!({"kind": "daily_at", "schedule": "04:00", "tz": "Europe/Berlin"})),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{reply}");
            assert_eq!(reply["next_runs"].as_array().unwrap().len(), 5);
            assert_eq!(reply["next_runs"][0], "2027-01-10T03:00:00.000Z");
            rig.world.app.state.shutdown.cancel();
        })
    })
    .await;
}

/// Ticks every ten minutes from `from` to `to` and returns the local dates the schedule ran on.
async fn run_through(rig: &Rig, id: &str, from: &str, to: &str, zone: &str) -> Vec<String> {
    let tz = jiff::tz::TimeZone::get(zone).unwrap();
    let (mut now, end) = (at(from), at(to));
    while now <= end {
        rig.tick(&now.to_string()).await;
        rig.finish_commands().await;
        now = now
            .checked_add(jiff::SignedDuration::from_mins(10))
            .unwrap();
    }
    // One more pass lets the last run see its command finish.
    rig.tick(&now.to_string()).await;
    rig.runs(id)
        .await
        .into_iter()
        .map(|run| {
            assert_eq!(run.outcome, "succeeded", "{run:?}");
            at(&run.scheduled_for)
                .to_zoned_datetime(tz.clone())
                .date()
                .to_string()
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_daily_schedule_fires_once_a_day_across_dst_changes() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            // Spring forward: 02:30 does not exist on 2027-03-14 in New York.
            let rig = Rig::new(db.clone(), "2027-03-12T12:00:00Z").await;
            let own = rig.world.entities.server_own.clone();
            let (status, spring) = rig
                .create(
                    Who::Owner,
                    &own,
                    restart_body("spring", "daily_at", "02:30", "America/New_York"),
                )
                .await;
            assert_eq!(status, StatusCode::CREATED, "{spring}");
            let id = spring["id"].as_str().unwrap().to_owned();
            let dates = run_through(
                &rig,
                &id,
                "2027-03-12T12:00:00Z",
                "2027-03-15T12:00:00Z",
                "America/New_York",
            )
            .await;
            assert_eq!(dates, ["2027-03-13", "2027-03-14", "2027-03-15"]);
            assert_eq!(dates.iter().collect::<BTreeSet<_>>().len(), dates.len());

            let (status, _) = rig
                .send(
                    Who::Owner,
                    Method::DELETE,
                    &format!("/api/v1/servers/{own}/schedules/{id}"),
                    None,
                )
                .await;
            assert_eq!(status, StatusCode::NO_CONTENT);

            // Fall back: 01:30 happens twice on 2027-11-07 and runs once.
            *rig.clock.0.lock().unwrap() = at("2027-11-05T12:00:00Z");
            let (_, fall) = rig
                .create(
                    Who::Owner,
                    &own,
                    restart_body("fall", "daily_at", "01:30", "America/New_York"),
                )
                .await;
            let id = fall["id"].as_str().unwrap().to_owned();
            let dates = run_through(
                &rig,
                &id,
                "2027-11-05T12:00:00Z",
                "2027-11-07T12:00:00Z",
                "America/New_York",
            )
            .await;
            assert_eq!(dates, ["2027-11-06", "2027-11-07"]);
            rig.world.app.state.shutdown.cancel();
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_warning_goes_out_before_the_action() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let rig = Rig::new(db.clone(), "2027-01-10T03:00:00Z").await;
            let (port, handle) = serve(&rig.world).await;
            let identity = Identity::enroll(&rig.world, 61).await;
            let mut woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
            let server = Uuid::new_v4().to_string();
            insert_server(
                &db,
                server_row(&server, &identity.host_id, &rig.world.owner.0.id, "running"),
            )
            .await;
            let (status, body) = rig
                .create(
                    Who::Admin,
                    &server,
                    json!({
                        "name": "nightly restart", "kind": "daily_at", "schedule": "04:00",
                        "tz": "UTC", "action": "restart", "warn_before_secs": 300,
                        "warn_command_template": "say Restarting in {minutes} minutes"
                    }),
                )
                .await;
            assert_eq!(status, StatusCode::CREATED, "{body}");
            let id = body["id"].as_str().unwrap().to_owned();
            assert_eq!(body["next_run_at"], "2027-01-10T04:00:00.000Z");

            // Nothing happens ahead of the warning window.
            let idle = rig.tick("2027-01-10T03:50:00Z").await;
            assert_eq!((idle.warned, idle.started), (0, 0));
            assert!(rig.command_kinds(&identity.host_id).await.is_empty());

            // Five minutes ahead the warning goes out, once.
            let first = rig.tick("2027-01-10T03:55:20Z").await;
            assert_eq!((first.warned, first.started), (1, 0));
            let again = rig.tick("2027-01-10T03:57:00Z").await;
            assert_eq!((again.warned, again.started), (0, 0));
            let warning = next(&mut woven).await;
            match &warning.kind {
                CommandKind::ConsoleInput { line, .. } => {
                    assert_eq!(line.expose(), "say Restarting in 5 minutes");
                }
                other => panic!("unexpected {other:?}"),
            }
            assert_eq!(rig.command_kinds(&identity.host_id).await.len(), 1);

            // At the time the restart is queued, after the warning.
            let ran = rig.tick("2027-01-10T04:00:10Z").await;
            assert_eq!(ran.started, 1);
            let restart = next(&mut woven).await;
            // Nobody asked for it, so the host refuses it while the world is missing.
            assert!(matches!(
                restart.kind,
                CommandKind::ServerRestart {
                    first_start: false,
                    ..
                }
            ));
            let sent = rig.command_kinds(&identity.host_id).await;
            let kinds: Vec<&str> = sent.iter().map(|(_, k)| k.name()).collect();
            assert_eq!(kinds, ["console_input", "server_restart"]);
            assert!(sent[0].0 < sent[1].0);

            let runs = rig.runs(&id).await;
            assert_eq!(runs.len(), 1);
            assert_eq!(runs[0].outcome, "running");
            // The commands a schedule queues are attributed to its creator and name the schedule.
            let repo = SqlCommandRepo::new(db.clone());
            for kind in ["console_input", "server_restart"] {
                let rows = repo.open_of_kind(&identity.host_id, kind).await.unwrap();
                assert_eq!(rows.len(), 1, "{kind}");
                assert_eq!(
                    rows[0].actor_id.as_deref(),
                    Some(rig.world.admin.0.id.as_str()),
                    "{kind}"
                );
            }
            let noted = rig
                .world
                .app
                .audit
                .events()
                .into_iter()
                .any(|e| e.action == "command.enqueue" && e.summary.contains(&id));
            assert!(noted, "the audit entry names the schedule");
            assert_eq!(runs[0].command_id.as_deref(), Some(sent[1].0.as_str()));
            let audited = rig.world.app.audit.actions();
            assert!(audited.contains(&"server.schedule.run"), "{audited:?}");

            stop(&rig.world, handle).await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_do_not_overlap_and_missed_runs_follow_the_policy() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let rig = Rig::new(db, "2027-01-10T00:00:00Z").await;
            let own = rig.world.entities.server_own.clone();
            let task = |name: &str, minute: &str, policy: &str| {
                json!({
                    "name": name, "kind": "cron", "schedule": format!("{minute} * * * *"),
                    "tz": "UTC", "action": "restart", "missed_policy": policy
                })
            };
            let (_, first) = rig
                .create(Who::Owner, &own, task("first", "0", "skip"))
                .await;
            let (_, second) = rig
                .create(Who::Owner, &own, task("second", "0", "skip"))
                .await;
            let (first, second) = (
                first["id"].as_str().unwrap().to_owned(),
                second["id"].as_str().unwrap().to_owned(),
            );

            // Both come due together: one starts, the other is recorded as skipped.
            let report = rig.tick("2027-01-10T01:00:05Z").await;
            assert_eq!((report.started, report.skipped), (1, 1));
            let outcomes: BTreeSet<String> = rig
                .runs(&first)
                .await
                .into_iter()
                .chain(rig.runs(&second).await)
                .map(|r| r.outcome)
                .collect();
            assert_eq!(
                outcomes,
                BTreeSet::from(["running".to_owned(), "skipped".to_owned()])
            );

            // While that run is open the next hour is skipped too; once it ends runs resume.
            let report = rig.tick("2027-01-10T02:00:05Z").await;
            assert_eq!((report.started, report.skipped), (0, 2));
            rig.finish_commands().await;
            let report = rig.tick("2027-01-10T03:00:05Z").await;
            assert_eq!((report.started, report.skipped), (1, 1));
            rig.finish_commands().await;

            // The server was down for hours: `skip` leaves the missed runs out.
            let queued = |rig: &Rig| {
                let repo = SqlCommandRepo::new(rig.db.clone());
                let host = rig.world.entities.host_own.clone();
                async move {
                    repo.open_of_kind(&host, "server_restart")
                        .await
                        .unwrap()
                        .len()
                }
            };
            let before = queued(&rig).await;
            let report = rig.tick("2027-01-10T08:30:00Z").await;
            assert_eq!((report.started, report.skipped), (0, 2));
            assert_eq!(queued(&rig).await, before);
            let missed = rig.runs(&first).await;
            assert_eq!(missed.last().unwrap().outcome, "missed");
            let row = rig.schedules().repo().get(&first).await.unwrap().unwrap();
            assert_eq!(row.next_run_at.as_deref(), Some("2027-01-10T09:00:00.000Z"));

            // `run_once` runs once however many runs were missed.
            let (_, catch_up) = rig
                .create(Who::Owner, &own, task("catch up", "0", "run_once"))
                .await;
            let catch_up = catch_up["id"].as_str().unwrap().to_owned();
            let report = rig.tick("2027-01-10T11:00:05Z").await;
            assert!(report.started >= 1, "{report:?}");
            rig.finish_commands().await;
            let report = rig.tick("2027-01-10T15:20:00Z").await;
            assert!(report.started >= 1, "{report:?}");
            let runs = rig.runs(&catch_up).await;
            let late: Vec<_> = runs
                .iter()
                .filter(|r| r.started_at.starts_with("2027-01-10T15:20"))
                .collect();
            assert_eq!(late.len(), 1);
            assert_ne!(late[0].outcome, "missed");

            // History stays bounded.
            let (_, busy) = rig
                .create(Who::Owner, &own, task("busy", "*/15", "skip"))
                .await;
            let busy = busy["id"].as_str().unwrap().to_owned();
            let mut now = at("2027-01-11T00:00:00Z");
            for _ in 0..80 {
                rig.tick(&now.to_string()).await;
                rig.finish_commands().await;
                now = now
                    .checked_add(jiff::SignedDuration::from_mins(15))
                    .unwrap();
            }
            assert_eq!(rig.runs(&busy).await.len(), 50);
            rig.world.app.state.shutdown.cancel();
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_creator_who_loses_a_permission_disables_the_schedule() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let rig = Rig::new(db.clone(), "2027-01-10T00:00:00Z").await;
            let own = rig.world.entities.server_own.clone();
            let edit = Who::Granted(Level::Edit);
            let (status, body) = rig
                .create(
                    edit,
                    &own,
                    restart_body("nightly", "cron", "0 4 * * *", "UTC"),
                )
                .await;
            assert_eq!(status, StatusCode::CREATED, "{body}");
            let id = body["id"].as_str().unwrap().to_owned();
            let (_, owner_made) = rig
                .create(
                    Who::Owner,
                    &own,
                    restart_body("owner", "cron", "0 4 * * *", "UTC"),
                )
                .await;
            let owner_made = owner_made["id"].as_str().unwrap().to_owned();

            // Still allowed: nothing changes.
            let report = rig.tick("2027-01-10T01:00:00Z").await;
            assert_eq!(report.disabled, 0);

            // The Edit grant on the server goes away.
            let editor = rig.world.levels[&Level::Edit].0.id.clone();
            let grants = SqlGrantRepo::new(db.clone());
            for grant in grants.for_user(&editor).await.unwrap() {
                let (grants, grant_id) = (grants.clone(), grant.id.clone());
                db.tx(move |tx| Box::pin(async move { grants.delete_in(tx, &grant_id).await }))
                    .await
                    .unwrap();
            }
            let report = rig.tick("2027-01-10T02:00:00Z").await;
            assert_eq!(report.disabled, 1);
            let row = rig.schedules().repo().get(&id).await.unwrap().unwrap();
            assert!(!row.enabled);
            assert!(row.disabled_reason.unwrap().contains("permission"));
            // Nothing ran for it, and the owner's schedule is untouched.
            let due = rig.tick("2027-01-10T04:00:10Z").await;
            assert_eq!(due.started, 1);
            assert!(rig.runs(&id).await.is_empty());
            assert_eq!(rig.runs(&owner_made).await.len(), 1);
            assert!(
                rig.world
                    .app
                    .audit
                    .actions()
                    .contains(&"server.schedule.disable")
            );

            // It shows as disabled with the reason; saving it again as an account that holds
            // the verbs enables it and makes that account the one it runs as.
            let (_, shown) = rig
                .send(
                    Who::Owner,
                    Method::GET,
                    &format!("/api/v1/servers/{own}/schedules/{id}"),
                    None,
                )
                .await;
            assert_eq!(shown["enabled"], false);
            assert!(
                shown["disabled_reason"]
                    .as_str()
                    .unwrap()
                    .contains("permission")
            );
            let (status, shown) = rig
                .send(
                    Who::Owner,
                    Method::PUT,
                    &format!("/api/v1/servers/{own}/schedules/{id}"),
                    Some(restart_body("nightly", "cron", "0 4 * * *", "UTC")),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{shown}");
            assert_eq!(shown["enabled"], true);
            assert_eq!(shown["run_as"], json!(rig.world.owner.0.id));
            assert!(shown["disabled_reason"].is_null());
            rig.world.app.state.shutdown.cancel();
        })
    })
    .await;
}

async fn next(woven: &mut FakeWoven) -> Command {
    loop {
        let command = woven.command().await;
        woven.ack(command.command_id).await;
        if matches!(
            command.kind,
            CommandKind::DesiredStateSync { .. }
                | CommandKind::ConfigApply { .. }
                | CommandKind::LaunchValuesSet { .. }
        ) {
            woven.result(command.command_id, Outcome::Succeeded).await;
            continue;
        }
        return command;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cleanup_deletes_only_old_matching_files_of_the_log_directory() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let rig = Rig::new(db.clone(), "2027-01-10T00:00:00Z").await;
            let (port, handle) = serve(&rig.world).await;
            let identity = Identity::enroll(&rig.world, 62).await;
            let mut woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
            let server = Uuid::new_v4().to_string();
            insert_server(
                &db,
                server_row(&server, &identity.host_id, &rig.world.owner.0.id, "stopped"),
            )
            .await;
            let (status, body) = rig
                .create(
                    Who::Admin,
                    &server,
                    json!({
                        "name": "tidy logs", "kind": "cron", "schedule": "0 5 * * *", "tz": "UTC",
                        "action": "cleanup",
                        "params": {"root": "logs", "globs": ["*.log"], "older_than_days": 14}
                    }),
                )
                .await;
            assert_eq!(status, StatusCode::CREATED, "{body}");
            let id = body["id"].as_str().unwrap().to_owned();
            // A root the game does not define is refused when the run starts, not at a path.
            let (_, escape) = rig
                .create(
                    Who::Admin,
                    &rig.world.entities.server_other.clone(),
                    json!({
                        "name": "bad root", "kind": "cron", "schedule": "0 6 * * *", "tz": "UTC",
                        "action": "cleanup",
                        "params": {"root": "world", "globs": ["*.log"], "older_than_days": 14}
                    }),
                )
                .await;
            let escape = escape["id"].as_str().unwrap().to_owned();

            let now_ms = at("2027-01-10T05:00:30Z").as_millisecond();
            let day = 86_400_000_i64;
            let entry = |name: &str, kind, age_days: i64| DirEntry {
                name: name.into(),
                kind,
                size_bytes: 1,
                modified_at: Some(now_ms - age_days * day),
            };
            let listing = vec![
                entry("old.log", FileKind::File, 40),
                entry("fresh.log", FileKind::File, 2),
                entry("old.txt", FileKind::File, 40),
                entry("archive", FileKind::Dir, 40),
                entry("link.log", FileKind::Link, 40),
            ];
            let servers = rig.world.app.state.servers().unwrap().clone();
            let tick = async {
                servers
                    .schedules
                    .get()
                    .unwrap()
                    .tick(&servers, at("2027-01-10T05:00:30Z"))
                    .await
            };
            let host = async {
                let command = next(&mut woven).await;
                let CommandKind::FileList { path, .. } = &command.kind else {
                    panic!("unexpected {:?}", command.kind);
                };
                assert_eq!(path, "logs");
                woven
                    .send(Frame::Result(CommandResult {
                        command_id: command.command_id,
                        outcome: Outcome::Succeeded,
                        data: Some(ResultData::DirListing {
                            entries: listing,
                            truncated: false,
                            skipped: 0,
                        }),
                    }))
                    .await;
                let delete = next(&mut woven).await;
                let CommandKind::FileDelete {
                    path, recursive, ..
                } = &delete.kind
                else {
                    panic!("unexpected {:?}", delete.kind);
                };
                assert_eq!(path, "logs/old.log");
                assert!(!recursive);
                woven.result(delete.command_id, Outcome::Succeeded).await;
            };
            let (report, ()) = tokio::join!(tick, host);
            assert_eq!(report.unwrap().started, 1);
            let run = rig.runs(&id).await.pop().unwrap();
            assert_eq!(run.message, "1 files queued for deletion");

            // The second schedule names no log directory called `world`.
            let report = rig.tick("2027-01-10T06:00:30Z").await;
            assert_eq!(report.started, 1);
            let failed = rig.runs(&escape).await.pop().unwrap();
            assert_eq!(failed.outcome, "failed");
            assert!(
                failed.message.starts_with("cleanup_root_unknown"),
                "{}",
                failed.message
            );
            stop(&rig.world, handle).await;
        })
    })
    .await;
}
