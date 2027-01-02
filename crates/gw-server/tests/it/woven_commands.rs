//! The command queue end to end: a fake Woven on the real listener receives commands from
//! the dispatcher and answers them, and users see and cancel activities over the API.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_session, woven_support, ws_support};

use std::sync::{Arc, Mutex};
use std::time::Duration;

use auth_support::Call;
use authz::Relation::Own;
use authz::{Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::repo::commands::{self as states, ClaimOutcome, CommandRepo, CommandRow};
use gw_protocol::browser::{EventPayload, ServerMessage};
use gw_protocol::command::{CommandKind, ConfigFile, ConfigScope};
use gw_protocol::envelope::{Body, UpdateOutcome, UpdatePhase};
use gw_protocol::event::{
    Ack, BusyReason, CommandResult, Event, Outcome, Progress, ServerRunState,
};
use gw_server::audit::AuditActor;
use gw_server::auth::{now, timestamp};
use gw_server::rbac::Level;
use gw_server::woven::commands::{
    CommandActor, CommandService, DispatchRefusal, HookFuture, NewCommand, PreDispatchAuthorize,
    SteamAccountOwner, WOVEN_RESTARTED,
};
use gw_server::woven::dispatcher::INGEST_RETRY_SECS;
use gw_server::woven::listener::ListenerHandle;
use harness::with_each_backend;
use serde_json::json;
use uuid::Uuid;
use woven_session::{FakeWoven, Identity, WAIT, hello, serve, stop};
use woven_support::{exec, rig};

/// How long a test listens to be sure nothing more arrives.
const QUIET: Duration = Duration::from_millis(600);

struct Rig {
    world: World,
    port: u16,
    handle: ListenerHandle,
}

impl Rig {
    async fn new(db: gw_db::Db) -> Self {
        let (world, _) = rig(db).await;
        let (port, handle) = serve(&world).await;
        Self {
            world,
            port,
            handle,
        }
    }

    fn commands(&self) -> Arc<CommandService> {
        Arc::clone(self.world.app.state.woven.as_ref().unwrap().commands())
    }

    async fn woven(&self, ip: u8) -> (Identity, FakeWoven) {
        let identity = Identity::enroll(&self.world, ip).await;
        let fake = FakeWoven::connect(self.port, &identity, hello("0.1.0")).await;
        (identity, fake)
    }

    fn admin(&self) -> CommandActor {
        actor(&self.world.admin.0)
    }

    async fn enqueue(&self, host: &str, kind: CommandKind) -> CommandRow {
        self.commands()
            .enqueue(NewCommand::new(host, kind, self.admin()))
            .await
            .unwrap()
    }

    async fn row(&self, id: &str) -> CommandRow {
        self.commands().get(id).await.unwrap().unwrap()
    }

    /// Wait until command `id` satisfies `done`.
    async fn until(&self, id: &str, done: impl Fn(&CommandRow) -> bool) -> CommandRow {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let row = self.row(id).await;
            if done(&row) {
                return row;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "command never reached the expected state: {row:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn state(&self, id: &str, state: &str) -> CommandRow {
        self.until(id, |r| r.state == state).await
    }

    /// Run the lease expiry as if `secs` had passed.
    async fn expire_after(&self, secs: i64) -> gw_server::woven::commands::ExpiryReport {
        self.commands()
            .expire_leases(now() + time::Duration::seconds(secs))
            .await
            .unwrap()
    }

    async fn stop(self) {
        stop(&self.world, self.handle).await;
    }
}

fn actor(user: &gw_db::repo::users::UserRow) -> CommandActor {
    CommandActor::User(AuditActor::User {
        id: user.id.clone(),
        username: user.username.clone(),
    })
}

fn uuid(id: &str) -> Uuid {
    Uuid::parse_str(id).unwrap()
}

fn start(server: Uuid) -> CommandKind {
    CommandKind::ServerStart {
        server_id: server,
        profile: None,
        first_start: false,
    }
}

fn restarted() -> Outcome {
    Outcome::Failed {
        code: WOVEN_RESTARTED.into(),
        message: "Woven restarted".into(),
    }
}

fn leak(path: String) -> &'static str {
    Box::leak(path.into_boxed_str())
}

#[tokio::test(flavor = "multi_thread")]
async fn mutating_commands_run_one_at_a_time_per_server() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        let (identity, mut woven) = rig.woven(11).await;
        let host = identity.host_id.as_str();
        let server = Uuid::new_v4();
        let first = rig.enqueue(host, start(server)).await;
        let second = rig
            .enqueue(
                host,
                CommandKind::ServerStop {
                    server_id: server,
                    graceful_timeout_secs: 30,
                },
            )
            .await;
        let console = rig
            .enqueue(
                host,
                CommandKind::ConsoleInput {
                    server_id: server,
                    line: "say hello".into(),
                    step: None,
                },
            )
            .await;
        assert_eq!(
            first.actor_id.as_deref(),
            Some(rig.world.admin.0.id.as_str())
        );

        // The start goes out; the console line bypasses the queue; the stop waits.
        let mut sent = [woven.command().await, woven.command().await];
        sent.sort_by_key(|c| c.command_id);
        assert_eq!(sent[0].command_id, uuid(&first.id));
        assert_eq!((sent[0].attempt, sent[0].lease_secs), (1, 60));
        assert_eq!(sent[1].command_id, uuid(&console.id));
        assert!(woven.command_within(QUIET).await.is_none());
        assert_eq!(rig.row(&second.id).await.state, states::QUEUED);

        woven.ack(uuid(&first.id)).await;
        rig.state(&first.id, states::ACKED).await;
        woven.result(uuid(&first.id), Outcome::Succeeded).await;
        let next = woven.command().await;
        assert_eq!(next.command_id, uuid(&second.id));
        let done = rig.row(&first.id).await;
        assert_eq!(done.state, states::SUCCEEDED);
        assert!(done.finished_at.is_some() && done.lease_until.is_none());

        woven.close().await;
        rig.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn expired_leases_requeue_retryable_commands_until_attempts_run_out() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        let (identity, mut woven) = rig.woven(12).await;
        let command = rig.enqueue(&identity.host_id, start(Uuid::new_v4())).await;
        for attempt in 1..=3 {
            let sent = woven.command().await;
            assert_eq!(
                (sent.command_id, sent.attempt),
                (uuid(&command.id), attempt)
            );
            assert_eq!(
                rig.expire_after(30).await.requeued,
                0,
                "the lease still runs"
            );
            let report = rig.expire_after(120).await;
            if attempt < 3 {
                assert_eq!(report.requeued, 1);
            } else {
                assert_eq!(report.expired, 1);
            }
        }
        let row = rig.state(&command.id, states::EXPIRED).await;
        assert_eq!(row.error_code.as_deref(), Some("lease_expired"));
        assert_eq!(row.attempt, 3);
        assert!(woven.command_within(QUIET).await.is_none());

        // The actor hears about it.
        let cookie = rig.world.session_for(Who::Admin).await.unwrap();
        let reply = rig
            .world
            .app
            .send(Call::get("/api/v1/notifications").cookie(&cookie).build())
            .await;
        assert!(
            reply
                .body
                .to_string()
                .contains(&format!("/activity/{}", command.id)),
            "{}",
            reply.body
        );

        // While ingest is closed nothing expires.
        let commands = rig.commands();
        let paused = rig.enqueue(&identity.host_id, start(Uuid::new_v4())).await;
        woven.command().await;
        commands.set_ingest_open(false).await.unwrap();
        assert!(rig.expire_after(600).await.paused);
        assert_eq!(rig.row(&paused.id).await.state, states::DISPATCHED);
        commands.set_ingest_open(true).await.unwrap();
        assert_eq!(
            rig.expire_after(30).await.requeued,
            0,
            "reopening renews leases"
        );

        woven.close().await;
        rig.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn heartbeats_keep_a_lease_until_the_command_is_no_longer_listed() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        let (identity, mut woven) = rig.woven(13).await;
        let command = rig
            .enqueue(
                &identity.host_id,
                CommandKind::ServerRestart {
                    server_id: Uuid::new_v4(),
                    graceful_timeout_secs: 10,
                    profile: None,
                    first_start: false,
                },
            )
            .await;
        woven.command().await;
        woven.ack(uuid(&command.id)).await;
        rig.state(&command.id, states::ACKED).await;

        // Shorten the lease, then let a heartbeat renew it.
        let short = timestamp(now() + time::Duration::seconds(1));
        let sql = "UPDATE commands SET lease_until = $1 WHERE id = $2";
        exec(rig.world.db(), sql, sql, &short, &command.id).await;
        woven.heartbeat(vec![uuid(&command.id)]).await;
        rig.until(&command.id, |r| {
            r.lease_until.as_deref() > Some(short.as_str())
        })
        .await;
        let report = rig.expire_after(30).await;
        assert_eq!((report.expired, report.requeued), (0, 0));

        // Heartbeats that no longer list it leave the lease to run out.
        woven.heartbeat(vec![Uuid::new_v4()]).await;
        let report = rig.expire_after(90).await;
        assert_eq!(report.expired, 1);
        let row = rig.row(&command.id).await;
        assert_eq!(row.state, states::EXPIRED);
        // A restart is not replayed.
        assert!(woven.command_within(QUIET).await.is_none());

        woven.close().await;
        rig.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_woven_restart_fails_unsafe_commands_and_requeues_retryable_ones() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        let (identity, mut woven) = rig.woven(14).await;
        let host = identity.host_id.as_str();
        let unsafe_kinds = [
            CommandKind::ServerInstall {
                server_id: Uuid::new_v4(),
                game_id: "valheim".into(),
                branch: None,
                manual: None,
            },
            CommandKind::ServerRestart {
                server_id: Uuid::new_v4(),
                graceful_timeout_secs: 10,
                profile: None,
                first_start: false,
            },
            CommandKind::BackupRestore {
                server_id: Uuid::new_v4(),
                backup_id: Uuid::new_v4(),
                source_server_id: None,
                sha256: "0".repeat(64),
                include: vec!["world".to_owned()],
            },
        ];
        let mut failing = Vec::new();
        for kind in unsafe_kinds {
            failing.push(rig.enqueue(host, kind).await);
        }
        let listing = rig
            .enqueue(
                host,
                CommandKind::FileList {
                    server_id: Uuid::new_v4(),
                    path: "config".into(),
                },
            )
            .await;
        for _ in 0..4 {
            let sent = woven.command().await;
            woven.ack(sent.command_id).await;
            woven.result(sent.command_id, restarted()).await;
        }
        for row in &failing {
            let row = rig.state(&row.id, states::FAILED).await;
            assert_eq!(
                row.error_code.as_deref(),
                Some(WOVEN_RESTARTED),
                "{}",
                row.kind
            );
        }
        let again = woven.command().await;
        assert_eq!((again.command_id, again.attempt), (uuid(&listing.id), 2));
        woven.result(again.command_id, Outcome::Succeeded).await;
        rig.state(&listing.id, states::SUCCEEDED).await;
        assert!(woven.command_within(QUIET).await.is_none());

        woven.close().await;
        rig.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn woven_updates_follow_the_reported_version_or_expire() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let rig = Rig::new(db).await;
            let (identity, mut woven) = rig.woven(15).await;
            let host = identity.host_id.as_str();
            let update = |version: &str| {
                NewCommand::new(
                    host,
                    CommandKind::WovenUpdate {
                        manifest: format!("manifest for {version}"),
                        artifact_url: format!("https://updates.example.test/woven-{version}"),
                        signature: String::new(),
                        artifact_key: String::new(),
                    },
                    rig.admin(),
                )
                .expect_version(version)
            };
            let commands = rig.commands();
            let first = commands.enqueue(update("0.2.0")).await.unwrap();
            let sent = woven.command().await;
            assert_eq!(sent.lease_secs, 15 * 60);
            woven.ack(sent.command_id).await;
            // A later result can be stored before an ack that was sent first.
            rig.state(&first.id, states::ACKED).await;
            // A restart report is expected while Woven updates itself; it changes nothing.
            let marker = rig
                .enqueue(
                    host,
                    CommandKind::FileList {
                        server_id: Uuid::new_v4(),
                        path: "logs".into(),
                    },
                )
                .await;
            woven.command().await;
            woven.result(sent.command_id, restarted()).await;
            woven.result(uuid(&marker.id), Outcome::Succeeded).await;
            rig.state(&marker.id, states::SUCCEEDED).await;
            assert_eq!(rig.row(&first.id).await.state, states::ACKED);

            // The new version says hello: the update succeeded.
            woven.close().await;
            let mut woven = FakeWoven::connect(rig.port, &identity, hello("0.2.0")).await;
            rig.state(&first.id, states::SUCCEEDED).await;

            // A rolled back update fails with the helper's reason.
            let second = commands.enqueue(update("0.3.0")).await.unwrap();
            woven.command().await;
            woven.close().await;
            let mut report = hello("0.2.0");
            report.update_outcome = Some(UpdateOutcome {
                from_version: "0.2.0".into(),
                to_version: "0.3.0".into(),
                phase: UpdatePhase::RolledBack,
                reason: Some("health check failed".into()),
            });
            let mut woven = FakeWoven::connect(rig.port, &identity, report).await;
            let row = rig.state(&second.id, states::FAILED).await;
            assert_eq!(row.error_code.as_deref(), Some("update_rolled_back"));

            // Without a verdict, it expires 15 minutes after dispatch; heartbeats cannot hold it.
            let third = commands.enqueue(update("0.4.0")).await.unwrap();
            woven.command().await;
            woven.heartbeat(vec![uuid(&third.id)]).await;
            assert_eq!(rig.expire_after(14 * 60).await.expired, 0);
            assert_eq!(rig.expire_after(16 * 60).await.expired, 1);
            assert_eq!(rig.row(&third.id).await.state, states::EXPIRED);

            woven.close().await;
            rig.stop().await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn late_and_duplicate_results() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        let (identity, mut woven) = rig.woven(16).await;
        let command = rig
            .enqueue(
                &identity.host_id,
                CommandKind::ServerRestart {
                    server_id: Uuid::new_v4(),
                    graceful_timeout_secs: 10,
                    profile: None,
                    first_start: false,
                },
            )
            .await;
        woven.command().await;
        assert_eq!(rig.expire_after(120).await.expired, 1);

        // Success after expiry is recorded, and marked.
        woven.result(uuid(&command.id), Outcome::Succeeded).await;
        let row = rig.state(&command.id, states::SUCCEEDED).await;
        assert!(row.completed_after_expiry);

        // A second result for a finished command is ignored.
        let marker = rig
            .enqueue(
                &identity.host_id,
                CommandKind::FileList {
                    server_id: Uuid::new_v4(),
                    path: "logs".into(),
                },
            )
            .await;
        woven.command().await;
        woven
            .result(
                uuid(&command.id),
                Outcome::Failed {
                    code: "boom".into(),
                    message: "late failure".into(),
                },
            )
            .await;
        woven.result(uuid(&marker.id), Outcome::Succeeded).await;
        rig.state(&marker.id, states::SUCCEEDED).await;
        let row = rig.row(&command.id).await;
        assert_eq!(
            (row.state.as_str(), row.error_code),
            (states::SUCCEEDED, None)
        );

        woven.close().await;
        rig.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn answers_from_another_host_are_dropped_and_audited() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        let (owner, mut woven) = rig.woven(17).await;
        let (_, mut intruder) = rig.woven(18).await;
        let command = rig
            .enqueue(
                &owner.host_id,
                CommandKind::FileList {
                    server_id: Uuid::new_v4(),
                    path: "saves".into(),
                },
            )
            .await;
        woven.command().await;
        intruder.ack(uuid(&command.id)).await;
        intruder.progress(uuid(&command.id), "listing", None).await;
        intruder.result(uuid(&command.id), Outcome::Succeeded).await;
        intruder
            .send(Body::Event(Event::ServerState {
                server_id: Uuid::new_v4(),
                state: ServerRunState::Stopped,
                detail: None,
                exit_code: None,
                config_hash: None,
                console_tail: Vec::new(),
                degraded_steps: Vec::new(),
            }))
            .await;
        let audit = Arc::clone(&rig.world.app.audit);
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let actions = audit.actions();
            let rejected = actions
                .iter()
                .filter(|a| **a == "woven.command_rejected")
                .count();
            if rejected == 3 && actions.contains(&"woven.server_state_rejected") {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "{actions:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let event = audit
            .events()
            .into_iter()
            .find(|e| e.action == "woven.command_rejected")
            .unwrap();
        assert!(matches!(&event.actor, AuditActor::Woven { id } if *id != owner.host_id));
        assert_eq!(rig.row(&command.id).await.state, states::DISPATCHED);

        // The owning host still finishes it.
        woven.result(uuid(&command.id), Outcome::Succeeded).await;
        rig.state(&command.id, states::SUCCEEDED).await;

        woven.close().await;
        intruder.close().await;
        rig.stop().await;
    })
    .await;
}

#[derive(Debug, Default)]
struct Refuse {
    seen: Mutex<Vec<String>>,
}

impl PreDispatchAuthorize for Refuse {
    fn authorize<'a>(
        &'a self,
        command: &'a CommandRow,
    ) -> HookFuture<'a, Result<(), DispatchRefusal>> {
        Box::pin(async move {
            self.seen.lock().unwrap().push(command.payload_json.clone());
            Err(DispatchRefusal {
                code: "steam_account_forbidden".into(),
                message: "the account may not use this Steam login".into(),
            })
        })
    }
}

fn config_apply(server: Uuid, content: &str) -> CommandKind {
    CommandKind::ConfigApply {
        server_id: server,
        scope: ConfigScope::Full,
        revision: 1,
        files: vec![ConfigFile::whole("server.cfg", content)],
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn secrets_are_sealed_at_rest_and_a_refusing_hook_stops_dispatch() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        let (identity, mut woven) = rig.woven(19).await;
        let commands = rig.commands();
        let plain = "motd = sealed words";

        // Sealed at rest, opened just in time for Woven, dropped once finished.
        let sent_row = rig
            .enqueue(&identity.host_id, config_apply(Uuid::new_v4(), plain))
            .await;
        assert!(!sent_row.payload_json.contains(plain));
        assert_eq!(
            commands
                .repo()
                .secret_ids(&sent_row.id)
                .await
                .unwrap()
                .len(),
            1
        );
        let sent = woven.command().await;
        let CommandKind::ConfigApply { files, .. } = &sent.kind else {
            panic!("expected config_apply");
        };
        assert_eq!(files[0].content.expose(), plain);
        woven.result(sent.command_id, Outcome::Succeeded).await;
        rig.state(&sent_row.id, states::SUCCEEDED).await;
        assert_eq!(
            commands
                .repo()
                .secret_ids(&sent_row.id)
                .await
                .unwrap()
                .len(),
            0
        );

        // A refusing hook fails the command with its code before anything is opened.
        let hook = Arc::new(Refuse::default());
        commands
            .hooks()
            .register_pre_dispatch("config_apply", Arc::clone(&hook) as _);
        let refused = rig
            .enqueue(&identity.host_id, config_apply(Uuid::new_v4(), plain))
            .await;
        let row = rig.state(&refused.id, states::FAILED).await;
        assert_eq!(row.error_code.as_deref(), Some("steam_account_forbidden"));
        let seen = hook.seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 1);
        assert!(!seen[0].contains(plain));
        assert!(woven.command_within(QUIET).await.is_none());
        assert_eq!(
            commands.repo().secret_ids(&refused.id).await.unwrap().len(),
            0
        );

        woven.close().await;
        rig.stop().await;
    })
    .await;
}

#[derive(Debug)]
struct OwnsSteam(String);

impl SteamAccountOwner for OwnsSteam {
    fn is_owner<'a>(
        &'a self,
        _command: &'a CommandRow,
        user_id: &'a str,
    ) -> HookFuture<'a, anyhow::Result<bool>> {
        Box::pin(async move { Ok(user_id == self.0) })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn steam_guard_codes_come_only_from_the_actor_or_the_steam_owner() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        let (identity, mut woven) = rig.woven(20).await;
        let server = rig.world.entities.server_own.clone();
        let install = rig
            .enqueue(
                &identity.host_id,
                CommandKind::ServerInstall {
                    server_id: uuid(&server),
                    game_id: "cs2".into(),
                    branch: None,
                    manual: None,
                },
            )
            .await;
        woven.command().await;
        woven.ack(uuid(&install.id)).await;
        rig.state(&install.id, states::ACKED).await;

        let path = format!("/api/v1/activity/{}/steam-guard", install.id);
        let relay = |who: Who| {
            let (world, path) = (&rig.world, path.clone());
            async move {
                let cookie = world.session_for(who).await.unwrap();
                world
                    .app
                    .send(
                        Call::post(&path)
                            .cookie(&cookie)
                            .json(json!({ "code": "AB12C" }))
                            .build(),
                    )
                    .await
            }
        };
        // The server's owner sees the install but neither started it nor owns its Steam login.
        let denied = relay(Who::Owner).await;
        assert_eq!(denied.status, StatusCode::FORBIDDEN, "{}", denied.body);
        assert_eq!(denied.body["code"], "steam_guard_forbidden");
        assert!(
            rig.world
                .app
                .audit
                .events()
                .iter()
                .any(|e| e.action == "command.steam_guard"
                    && e.outcome == gw_server::audit::AuditOutcome::Denied)
        );

        let relayed = relay(Who::Admin).await;
        assert_eq!(relayed.status, StatusCode::ACCEPTED, "{}", relayed.body);
        assert!(!relayed.body.to_string().contains("AB12C"));
        let sent = woven.command().await;
        let CommandKind::SteamGuardCode { command_id, code } = &sent.kind else {
            panic!("expected steam_guard_code");
        };
        assert_eq!(
            (*command_id, code.expose().as_str()),
            (uuid(&install.id), "AB12C")
        );

        // The Steam account's owner may relay too.
        rig.commands()
            .hooks()
            .register_steam_owner(Arc::new(OwnsSteam(rig.world.owner.0.id.clone())));
        assert_eq!(relay(Who::Owner).await.status, StatusCode::ACCEPTED);
        woven.command().await;

        woven.result(uuid(&install.id), Outcome::Succeeded).await;
        rig.state(&install.id, states::SUCCEEDED).await;
        let late = relay(Who::Admin).await;
        assert_eq!(late.status, StatusCode::CONFLICT);
        assert_eq!(late.body["code"], "not_waiting_for_code");

        woven.close().await;
        rig.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn progress_reaches_subscribed_browsers() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        let (identity, mut woven) = rig.woven(21).await;
        let live = ws_support::Live::start(rig.world.app.state.clone()).await;
        let cookie = rig.world.session_for(Who::Admin).await.unwrap();
        let mut browser = live.connect(&cookie).await;
        let server = rig.world.entities.server_own.clone();
        let topic = format!("server:{server}");
        browser.subscribe(&topic).await;
        assert!(matches!(
            browser.expect_message().await,
            ServerMessage::Subscribed { .. }
        ));

        let command = rig
            .enqueue(
                &identity.host_id,
                CommandKind::ServerUpdate {
                    server_id: uuid(&server),
                    branch: None,
                    manual: None,
                    validate: false,
                },
            )
            .await;
        woven.command().await;
        woven
            .progress(uuid(&command.id), "downloading", Some(40))
            .await;
        loop {
            if let ServerMessage::Event {
                topic: seen,
                payload: EventPayload::Activity { activity },
                ..
            } = browser.expect_message().await
                && activity.state == states::RUNNING
            {
                assert_eq!(seen, topic);
                assert_eq!(activity.id, command.id);
                assert_eq!(activity.phase.as_deref(), Some("downloading"));
                assert_eq!(activity.percent, Some(40));
                break;
            }
        }
        let row = rig.row(&command.id).await;
        assert_eq!(
            (row.state.as_str(), row.percent),
            (states::RUNNING, Some(40))
        );

        browser.close().await;
        woven.close().await;
        rig.stop().await;
        live.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn canceling_queued_and_running_activities() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        let (identity, mut woven) = rig.woven(22).await;
        let cookie = rig.world.session_for(Who::Admin).await.unwrap();
        let cancel = |id: &str| {
            let (world, cookie, path) = (
                &rig.world,
                cookie.clone(),
                format!("/api/v1/activity/{id}/cancel"),
            );
            async move {
                world
                    .app
                    .send(Call::post(&path).cookie(&cookie).build())
                    .await
            }
        };

        // Queued on a host that is offline: canceled at once.
        let offline_host = rig.world.entities.host_own.clone();
        let queued = rig.enqueue(&offline_host, start(Uuid::new_v4())).await;
        let reply = cancel(&queued.id).await;
        assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
        assert_eq!(reply.body["state"], "canceled");

        // Running: Woven is asked to stop it and confirms.
        let install = rig
            .enqueue(
                &identity.host_id,
                CommandKind::ServerInstall {
                    server_id: Uuid::new_v4(),
                    game_id: "valheim".into(),
                    branch: None,
                    manual: None,
                },
            )
            .await;
        woven.command().await;
        woven.ack(uuid(&install.id)).await;
        rig.state(&install.id, states::ACKED).await;
        let reply = cancel(&install.id).await;
        assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
        assert_eq!(cancel(&install.id).await.status, StatusCode::ACCEPTED);
        let request = woven.command().await;
        let CommandKind::Cancel { command_id } = request.kind else {
            panic!("expected cancel");
        };
        assert_eq!(command_id, uuid(&install.id));
        assert!(
            woven.command_within(QUIET).await.is_none(),
            "asking twice sends one cancel"
        );
        woven.result(uuid(&install.id), Outcome::Canceled).await;
        woven.result(request.command_id, Outcome::Succeeded).await;
        rig.state(&install.id, states::CANCELED).await;
        rig.state(&request.command_id.to_string(), states::SUCCEEDED)
            .await;
        let again = cancel(&install.id).await;
        assert_eq!(again.status, StatusCode::CONFLICT);
        assert_eq!(again.body["code"], "already_finished");

        let listing = rig
            .enqueue(
                &offline_host,
                CommandKind::FileList {
                    server_id: Uuid::new_v4(),
                    path: "saves".into(),
                },
            )
            .await;
        let refused = cancel(&listing.id).await;
        assert_eq!(refused.status, StatusCode::CONFLICT);
        assert_eq!(refused.body["code"], "not_cancelable");

        let kill = rig
            .enqueue(
                &offline_host,
                CommandKind::ServerKill {
                    server_id: Uuid::new_v4(),
                },
            )
            .await;
        let refused = cancel(&kill.id).await;
        assert_eq!(refused.status, StatusCode::CONFLICT);
        assert_eq!(refused.body["code"], "not_cancelable");
        assert_eq!(rig.row(&kill.id).await.state, states::QUEUED);

        woven.close().await;
        rig.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_retention_job_removes_old_finished_commands_only() {
    use gw_db::repo::commands::{Finish, SqlCommandRepo};
    use gw_server::jobs::{Job, JobContext, JobDeps, TokioClock};
    use gw_server::woven::commands::{CommandRetention, DEFAULT_RETENTION_DAYS, RETENTION_SETTING};

    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db.clone()).await;
        assert_eq!(settings.get::<i64>(RETENTION_SETTING).unwrap(), 30);
        assert_eq!(DEFAULT_RETENTION_DAYS, 30);
        let commands = Arc::clone(world.app.state.woven.as_ref().unwrap().commands());
        let host = world.entities.host_own.clone();
        let admin = actor(&world.admin.0);
        let mut ids = Vec::new();
        for _ in 0..3 {
            let row = commands
                .enqueue(NewCommand::new(&host, start(Uuid::new_v4()), admin.clone()))
                .await
                .unwrap();
            ids.push(row.id);
        }
        let repo = SqlCommandRepo::new(db.clone());
        let finish_id = ids[0].clone();
        let done = db
            .tx(move |tx| {
                Box::pin(async move {
                    repo.finish_in(
                        tx,
                        &finish_id,
                        &[states::QUEUED],
                        &Finish {
                            state: states::SUCCEEDED,
                            at: timestamp(now()),
                            error_code: None,
                            message: None,
                            result_json: None,
                            completed_after_expiry: false,
                        },
                    )
                    .await
                })
            })
            .await
            .unwrap();
        assert!(done);

        let deps = JobDeps::new(
            db.clone(),
            Arc::clone(&world.app.state.config),
            Arc::clone(&world.app.state.auth),
        )
        .unwrap()
        .with_settings(Some(Arc::clone(&settings)));
        let job = CommandRetention::new(&deps);
        let ctx_at = |days: i64| JobContext {
            run_id: "test".into(),
            cancel: tokio_util::sync::CancellationToken::new(),
            progress: gw_server::jobs::Progress::detached(),
            input: serde_json::Value::Null,
            clock: Arc::new(TokioClock::starting_at(
                jiff::Timestamp::now() + jiff::SignedDuration::from_hours(24 * days),
            )),
        };

        let report = job.run(&ctx_at(29)).await.unwrap();
        assert!(report.message.starts_with("0 "), "{}", report.message);
        let report = job.run(&ctx_at(31)).await.unwrap();
        assert!(report.message.starts_with("1 "), "{}", report.message);
        assert!(commands.get(&ids[0]).await.unwrap().is_none());
        for id in &ids[1..] {
            assert_eq!(
                commands.get(id).await.unwrap().unwrap().state,
                states::QUEUED
            );
        }
        assert!(
            gw_server::jobs::registry::build(&deps)
                .unwrap()
                .iter()
                .any(|job| job.name() == "commands.retention")
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn activity_routes_follow_authorization() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        let host = rig.world.entities.host_own.clone();
        let server = uuid(&rig.world.entities.server_own);
        let on_server = rig.enqueue(&host, start(server)).await;
        let to_cancel = rig.enqueue(&host, start(server)).await;
        let host_wide = rig.enqueue(&host, CommandKind::InventoryRefresh).await;
        let listing = rig
            .enqueue(
                &host,
                CommandKind::FileList {
                    server_id: server,
                    path: "saves".into(),
                },
            )
            .await;
        let install = rig
            .enqueue(
                &host,
                CommandKind::ServerInstall {
                    server_id: server,
                    game_id: "valheim".into(),
                    branch: None,
                    manual: None,
                },
            )
            .await;
        let at = timestamp(now());
        let lease = timestamp(now() + time::Duration::seconds(60));
        assert_eq!(
            rig.commands()
                .repo()
                .claim(&install.id, &at, &lease, None)
                .await
                .unwrap(),
            ClaimOutcome::Claimed
        );

        let one = |id: &str| leak(format!("/api/v1/activity/{id}"));
        let cancel = |id: &str| leak(format!("/api/v1/activity/{id}/cancel"));
        let code = |_: &authz::Ctx| json!({ "code": "AB12C" });
        let unknown = gw_db::new_id();
        let list = "/api/v1/activity";
        let steam = leak(format!("/api/v1/activity/{}/steam-guard", install.id));
        let view = Who::Granted(Level::View);
        let cases = [
            case(
                Method::GET,
                list,
                Who::Anonymous,
                Own,
                StatusCode::UNAUTHORIZED,
            ),
            case(Method::GET, list, view, Own, StatusCode::OK),
            case(Method::GET, list, Who::Unrelated, Own, StatusCode::OK),
            case(Method::GET, one(&on_server.id), view, Own, StatusCode::OK),
            case(
                Method::GET,
                one(&on_server.id),
                Who::Unrelated,
                Own,
                StatusCode::NOT_FOUND,
            ),
            case(
                Method::GET,
                one(&unknown),
                Who::Admin,
                Own,
                StatusCode::NOT_FOUND,
            ),
            case(
                Method::GET,
                one(&host_wide.id),
                view,
                Own,
                StatusCode::NOT_FOUND,
            ),
            case(
                Method::GET,
                one(&host_wide.id),
                Who::Owner,
                Own,
                StatusCode::OK,
            ),
            case(
                Method::GET,
                one(&host_wide.id),
                Who::Admin,
                Own,
                StatusCode::OK,
            ),
            case(
                Method::POST,
                cancel(&to_cancel.id),
                view,
                Own,
                StatusCode::FORBIDDEN,
            ),
            case(
                Method::POST,
                cancel(&to_cancel.id),
                Who::Unrelated,
                Own,
                StatusCode::NOT_FOUND,
            ),
            case(
                Method::POST,
                cancel(&unknown),
                Who::Admin,
                Own,
                StatusCode::NOT_FOUND,
            ),
            case(
                Method::POST,
                cancel(&listing.id),
                Who::Admin,
                Own,
                StatusCode::CONFLICT,
            ),
            case(
                Method::POST,
                cancel(&to_cancel.id),
                Who::Granted(Level::Stop),
                Own,
                StatusCode::ACCEPTED,
            ),
            case(
                Method::POST,
                steam,
                Who::Unrelated,
                Own,
                StatusCode::NOT_FOUND,
            )
            .with_body(code),
            case(Method::POST, steam, view, Own, StatusCode::FORBIDDEN).with_body(code),
            case(Method::POST, steam, Who::Admin, Own, StatusCode::ACCEPTED).with_body(code),
        ];
        authz_cases(&rig.world, &cases).await;

        // Lists hold only what the caller may see.
        let ids = |who: Who| {
            let world = &rig.world;
            async move {
                let cookie = world.session_for(who).await.unwrap();
                let reply = world
                    .app
                    .send(
                        Call::get("/api/v1/activity?filter[state]=queued&sort=created_at&dir=asc")
                            .cookie(&cookie)
                            .build(),
                    )
                    .await;
                assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
                reply.body["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|i| i["id"].as_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            }
        };
        let seen = ids(view).await;
        assert!(seen.contains(&on_server.id) && seen.contains(&listing.id));
        assert!(!seen.contains(&host_wide.id) && !seen.contains(&install.id));
        assert!(ids(Who::Owner).await.contains(&host_wide.id));
        assert_eq!(ids(Who::Unrelated).await.len(), 0);
        let cookie = rig.world.session_for(Who::Admin).await.unwrap();
        let bad = rig
            .world
            .app
            .send(
                Call::get("/api/v1/activity?filter[state]=lost")
                    .cookie(&cookie)
                    .build(),
            )
            .await;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST);
        let details = rig
            .world
            .app
            .send(Call::get(one(&on_server.id)).cookie(&cookie).build())
            .await;
        assert!(details.body.get("payload_json").is_none());
        assert_eq!(details.body["cancelable"], true);

        rig.stop().await;
    })
    .await;
}

fn result_body(id: Uuid) -> Body {
    Body::Result(CommandResult {
        command_id: id,
        outcome: Outcome::Succeeded,
        data: None,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn answers_are_receipted_once_handled_and_withheld_while_ingest_is_closed() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        let (identity, mut woven) = rig.woven(23).await;
        let command = rig.enqueue(&identity.host_id, start(Uuid::new_v4())).await;
        let id = uuid(&command.id);
        woven.command().await;
        woven.ack(id).await;
        rig.state(&command.id, states::ACKED).await;

        // Ingest closed: the result is neither stored nor receipted, and Woven is told busy.
        let commands = rig.commands();
        commands.set_ingest_open(false).await.unwrap();
        let refused = woven.send_frame(result_body(id)).await;
        let busy = woven.busy_within(WAIT).await.expect("busy");
        assert_eq!(busy.reason, BusyReason::Maintenance);
        assert_eq!(busy.retry_after_secs, INGEST_RETRY_SECS);
        assert!(!woven.receipts_within(QUIET).await.contains(&refused));
        assert_eq!(rig.row(&command.id).await.state, states::ACKED);

        // Open again: the resent result is stored before its receipt arrives.
        commands.set_ingest_open(true).await.unwrap();
        let resent = woven.send_frame(result_body(id)).await;
        woven.receipted(&[resent]).await;
        assert_eq!(rig.row(&command.id).await.state, states::SUCCEEDED);

        // Repeats for the finished command are ignored and still receipted; an ack is not
        // kept by Woven and gets no receipt.
        let repeat = woven.send_frame(result_body(id)).await;
        let progress = woven
            .send_frame(Body::Progress(Progress {
                command_id: id,
                phase: "late".into(),
                percent: None,
                message: String::new(),
            }))
            .await;
        let unknown = woven.send_frame(result_body(Uuid::new_v4())).await;
        woven.receipted(&[repeat, progress, unknown]).await;
        let ack = woven.send_frame(Body::Ack(Ack { command_id: id })).await;
        assert!(!woven.receipts_within(QUIET).await.contains(&ack));
        assert_eq!(rig.row(&command.id).await.state, states::SUCCEEDED);

        woven.close().await;
        rig.stop().await;
    })
    .await;
}
