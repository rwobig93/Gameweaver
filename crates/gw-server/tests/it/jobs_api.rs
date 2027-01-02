//! Job administration API: allow, deny and not-found rows, manual runs with their audit
//! events, overrides, the built-in cleanup job and configuration validation.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness};

use std::sync::Arc;
use std::time::Duration;

use auth_support::{Call, all_sessions, set_all_sessions};
use authz::{Case, Ctx, Relation, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::repo::job_run_log::{JobLogRow, JobProgressRow, JobRunLogRepo};
use gw_db::repo::job_runs::{JobRunRepo, JobRunRow, SqlJobRunRepo, outcome};
use gw_db::repo::roles::USER_ROLE_ID;
use gw_server::config::ServerConfig;
use gw_server::jobs::{
    Audience, Job, JobContext, JobDeps, JobFuture, JobRegistry, JobReport, JobScheduler,
    LeaseTimes, Schedule, SchedulerOptions, SystemClock,
};
use gw_server::rbac::catalog::Verb;
use harness::with_each_backend;
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

const JOBS: &str = "/api/v1/jobs";
const QUICK_RUN: &str = "/api/v1/jobs/test.quick/run";
const QUICK: &str = "/api/v1/jobs/test.quick";
const GATE_RUN: &str = "/api/v1/jobs/test.gate/run";
const MISSING_RUN: &str = "/api/v1/jobs/test.missing/run";
const MISSING: &str = "/api/v1/jobs/test.missing";

const QUICK_RUNS: &str = "/api/v1/jobs/test.quick/runs";
const GAMES_RUNS: &str = "/api/v1/jobs/test.games/runs";
const MISSING_RUNS: &str = "/api/v1/jobs/test.missing/runs";
/// Ended runs that the rig records, one of a job for operators and one of a job whose runs
/// holders of `game.manage` may read.
const QUICK_ONE: &str = "/api/v1/jobs/runs/run-quick";
const QUICK_LOG: &str = "/api/v1/jobs/runs/run-quick/log";
const QUICK_CANCEL: &str = "/api/v1/jobs/runs/run-quick/cancel";
const GAMES_ONE: &str = "/api/v1/jobs/runs/run-games";
const GAMES_LOG: &str = "/api/v1/jobs/runs/run-games/log";
const GAMES_CANCEL: &str = "/api/v1/jobs/runs/run-games/cancel";
const NO_ONE: &str = "/api/v1/jobs/runs/missing";
const NO_LOG: &str = "/api/v1/jobs/runs/missing/log";
const NO_CANCEL: &str = "/api/v1/jobs/runs/missing/cancel";

/// Finishes at once.
struct Quick;

impl Job for Quick {
    fn name(&self) -> &'static str {
        "test.quick"
    }
    fn description(&self) -> &'static str {
        "Finishes at once"
    }
    fn schedule(&self) -> Schedule {
        Schedule::Interval(std::time::Duration::from_hours(1))
    }
    fn run<'a>(&'a self, _ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async { Ok(JobReport::new("quick done")) })
    }
}

/// Reports what it does; its runs are for people who manage games, too.
struct Games;

impl Job for Games {
    fn name(&self) -> &'static str {
        "test.games"
    }
    fn description(&self) -> &'static str {
        "Reports what it does"
    }
    fn schedule(&self) -> Schedule {
        Schedule::Interval(Duration::from_hours(1))
    }
    fn audience(&self) -> Audience {
        Audience::GameManagers
    }
    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async {
            ctx.progress.stage("store details", Some(3));
            ctx.progress.info("added Valheim (896660)");
            ctx.progress.warn("no answer from 192.0.2.7:443");
            ctx.progress.count("added", 1);
            ctx.progress.advance(2);
            ctx.cancel.cancelled().await;
            Ok(JobReport::new("2 of 3 done"))
        })
    }
}

/// Runs until the test opens the gate.
struct Gate {
    open: Arc<Notify>,
    started: Arc<Notify>,
}

impl Job for Gate {
    fn name(&self) -> &'static str {
        "test.gate"
    }
    fn description(&self) -> &'static str {
        "Waits for the test"
    }
    fn schedule(&self) -> Schedule {
        Schedule::Interval(std::time::Duration::from_hours(1))
    }
    fn run<'a>(&'a self, _ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            self.started.notify_one();
            self.open.notified().await;
            Ok(JobReport::new("gate done"))
        })
    }
}

struct Rig {
    world: World,
    token: CancellationToken,
    scheduler: Arc<JobScheduler>,
    open: Arc<Notify>,
    started: Arc<Notify>,
}

async fn rig(db: gw_db::Db) -> Rig {
    let mut world = World::new(db.clone()).await;
    world
        .add_user("jobsmgr", &[USER_ROLE_ID], &[Verb::JobsManage])
        .await;
    world
        .add_user("gamesmgr", &[USER_ROLE_ID], &[Verb::GameManage])
        .await;
    for (id, job) in [("run-quick", "test.quick"), ("run-games", "test.games")] {
        let run = JobRunRow {
            id: id.to_owned(),
            job: job.to_owned(),
            started_at: "2026-01-01T00:00:00.000Z".to_owned(),
            finished_at: Some("2026-01-01T00:00:01.000Z".to_owned()),
            outcome: outcome::SUCCESS.to_owned(),
            trigger_kind: "schedule".to_owned(),
            ..JobRunRow::default()
        };
        SqlJobRunRepo::new(db.clone())
            .insert_run(&run)
            .await
            .unwrap();
    }
    let (open, started) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let mut registry = JobRegistry::new();
    registry.add(Quick);
    registry.add(Games);
    registry.add(Gate {
        open: Arc::clone(&open),
        started: Arc::clone(&started),
    });
    let token = CancellationToken::new();
    let scheduler = Arc::new(JobScheduler::new(
        registry.into_jobs().unwrap(),
        Arc::new(SqlJobRunRepo::new(db)),
        Arc::new(SystemClock),
        TimeZone::UTC,
        token.clone(),
        SchedulerOptions::default(),
    ));
    world.app.state = world.app.state.clone().with_jobs(Arc::clone(&scheduler));
    Rig {
        world,
        token,
        scheduler,
        open,
        started,
    }
}

fn enable(_: &Ctx) -> Value {
    json!({ "enabled": true })
}

fn bad_schedule(_: &Ctx) -> Value {
    json!({ "schedule": "whenever" })
}

fn route_cases() -> Vec<Case> {
    use Relation::Own;
    use Who::{Admin, Anonymous, Named, Unrelated};
    let (ok, accepted, unauth, forbidden, hidden, invalid) = (
        StatusCode::OK,
        StatusCode::ACCEPTED,
        StatusCode::UNAUTHORIZED,
        StatusCode::FORBIDDEN,
        StatusCode::NOT_FOUND,
        StatusCode::BAD_REQUEST,
    );
    let (operator, games, ended) = (Named("jobsmgr"), Named("gamesmgr"), StatusCode::CONFLICT);
    vec![
        case(Method::GET, QUICK_RUNS, Anonymous, Own, unauth),
        case(Method::GET, QUICK_RUNS, Unrelated, Own, forbidden),
        case(Method::GET, QUICK_RUNS, games, Own, forbidden),
        case(Method::GET, QUICK_RUNS, operator, Own, ok),
        case(Method::GET, GAMES_RUNS, Unrelated, Own, forbidden),
        case(Method::GET, GAMES_RUNS, games, Own, ok),
        case(Method::GET, MISSING_RUNS, games, Own, hidden),
        case(Method::GET, MISSING_RUNS, operator, Own, hidden),
        case(Method::GET, QUICK_ONE, Anonymous, Own, unauth),
        case(Method::GET, QUICK_ONE, Unrelated, Own, forbidden),
        case(Method::GET, QUICK_ONE, games, Own, hidden),
        case(Method::GET, QUICK_ONE, operator, Own, ok),
        case(Method::GET, GAMES_ONE, Unrelated, Own, forbidden),
        case(Method::GET, GAMES_ONE, games, Own, ok),
        case(Method::GET, NO_ONE, games, Own, hidden),
        case(Method::GET, NO_ONE, operator, Own, hidden),
        case(Method::GET, QUICK_LOG, Anonymous, Own, unauth),
        case(Method::GET, QUICK_LOG, Unrelated, Own, forbidden),
        case(Method::GET, QUICK_LOG, games, Own, hidden),
        case(Method::GET, QUICK_LOG, operator, Own, ok),
        case(Method::GET, GAMES_LOG, Unrelated, Own, forbidden),
        case(Method::GET, GAMES_LOG, games, Own, ok),
        case(Method::GET, NO_LOG, operator, Own, hidden),
        case(Method::POST, QUICK_CANCEL, Anonymous, Own, unauth),
        case(Method::POST, QUICK_CANCEL, Unrelated, Own, forbidden),
        case(Method::POST, GAMES_CANCEL, games, Own, forbidden),
        case(Method::POST, QUICK_CANCEL, operator, Own, ended),
        case(Method::POST, NO_CANCEL, operator, Own, hidden),
        case(Method::GET, JOBS, Anonymous, Own, unauth),
        case(Method::GET, JOBS, Unrelated, Own, forbidden),
        case(Method::GET, JOBS, Named("jobsmgr"), Own, ok),
        case(Method::GET, JOBS, Admin, Own, ok),
        case(Method::POST, QUICK_RUN, Anonymous, Own, unauth),
        case(Method::POST, QUICK_RUN, Unrelated, Own, forbidden),
        case(Method::POST, QUICK_RUN, Admin, Own, accepted),
        case(Method::POST, MISSING_RUN, Admin, Own, hidden),
        case(Method::POST, MISSING_RUN, Unrelated, Own, forbidden),
        case(Method::PATCH, QUICK, Anonymous, Own, unauth).with_body(enable),
        case(Method::PATCH, QUICK, Unrelated, Own, forbidden).with_body(enable),
        case(Method::PATCH, QUICK, Named("jobsmgr"), Own, ok).with_body(enable),
        case(Method::PATCH, QUICK, Admin, Own, invalid).with_body(bad_schedule),
        case(Method::PATCH, MISSING, Admin, Own, hidden).with_body(enable),
    ]
}

async fn call(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut call = Call::new(method, path).ip(77);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

#[tokio::test(flavor = "multi_thread")]
async fn job_routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        authz_cases(&rig.world, &route_cases()).await;
        rig.token.cancel();
        rig.scheduler.join().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_manual_run_is_recorded_audited_and_cannot_overlap() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let world = &rig.world;
        let (status, body) = call(world, Who::Admin, Method::POST, GATE_RUN, None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let run_id = body["run_id"].as_str().unwrap().to_owned();
        rig.started.notified().await;

        // A second start while the first runs is refused with a stable code.
        let (status, body) = call(world, Who::Admin, Method::POST, GATE_RUN, None).await;
        assert_eq!(
            (status, body["code"].as_str()),
            (StatusCode::CONFLICT, Some("job_running"))
        );

        let (_, listing) = call(world, Who::Admin, Method::GET, JOBS, None).await;
        let gate = listing
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["name"] == "test.gate")
            .unwrap();
        assert_eq!(gate["running"], true);
        assert_eq!(gate["last_run"]["outcome"], "running");
        assert_eq!(gate["last_run"]["trigger"], "manual");
        assert_eq!(gate["last_run"]["id"], run_id);

        rig.open.notify_one();
        rig.scheduler.join().await;
        let (_, listing) = call(world, Who::Admin, Method::GET, JOBS, None).await;
        let gate = listing
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["name"] == "test.gate")
            .unwrap();
        assert_eq!(gate["running"], false);
        assert_eq!(gate["last_run"]["outcome"], "success");
        assert_eq!(gate["last_run"]["message"], "gate done");

        // The refused attempt and the accepted one are both audited.
        let events = world.app.audit.events();
        let runs: Vec<_> = events.iter().filter(|e| e.action == "job.run").collect();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].target, Some(("job", "test.gate".to_owned())));
        assert_eq!(runs[0].actor.kind(), "user");
        assert_ne!(runs[0].outcome, runs[1].outcome);
        rig.token.cancel();
    })
    .await;
}

/// Wait until `check` has an answer.
async fn eventually<T, F: Future<Output = Option<T>>>(check: impl Fn() -> F) -> T {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if let Some(found) = check().await {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("nothing happened in time")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_shows_its_progress_and_log_and_can_be_canceled() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let world = &rig.world;
        let games = Who::Named("gamesmgr");
        let started = call(
            world,
            Who::Admin,
            Method::POST,
            "/api/v1/jobs/test.games/run",
            None,
        );
        let id = started.await.1["run_id"].as_str().unwrap().to_owned();
        let path = format!("/api/v1/jobs/runs/{id}");
        let run = eventually(|| async {
            let (status, run) = call(world, games, Method::GET, &path, None).await;
            assert_eq!(status, StatusCode::OK, "{run}");
            (run["done"] == 2).then_some(run)
        })
        .await;
        assert_eq!(run["stage"], "store details");
        assert_eq!(
            (&run["total"], &run["counters"]),
            (&json!(3), &json!({ "added": 1 }))
        );
        assert_eq!(
            (&run["log_lines"], &run["log_dropped"]),
            (&json!(3), &json!(0))
        );
        assert_eq!(
            (&run["trigger"], &run["outcome"]),
            (&json!("manual"), &json!("running"))
        );
        assert!(run["started_by"]["name"].is_string(), "{run}");

        let log = format!("{path}/log?after=1");
        let (_, body) = call(world, games, Method::GET, &log, None).await;
        let lines: Vec<_> = body["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| {
                (
                    l["seq"].as_u64().unwrap(),
                    l["level"].as_str().unwrap(),
                    l["text"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            lines,
            [
                (2, "info", "added Valheim (896660)"),
                (3, "warning", "no answer from [address]:443"),
            ]
        );
        let (status, _) = call(
            world,
            games,
            Method::GET,
            &format!("{path}/log?after=-1"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let cancel = format!("{path}/cancel");
        let (status, body) = call(world, Who::Admin, Method::POST, &cancel, None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        rig.scheduler.join().await;
        let (_, run) = call(world, games, Method::GET, &path, None).await;
        assert_eq!(
            (&run["outcome"], &run["message"]),
            (
                &json!("canceled"),
                &json!("canceled by an operator; 2 of 3 done")
            )
        );
        let (status, body) = call(world, Who::Admin, Method::POST, &cancel, None).await;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::CONFLICT, &json!("job_not_running"))
        );
        let events = world.app.audit.events();
        let canceled: Vec<_> = events.iter().filter(|e| e.action == "job.cancel").collect();
        assert_eq!(canceled.len(), 1);
        assert_eq!(canceled[0].target, Some(("job", "test.games".to_owned())));
        assert!(canceled[0].summary.contains(&id), "{}", canceled[0].summary);

        let listed = |filter: &'static str| async move {
            let path = format!("{GAMES_RUNS}{filter}");
            call(world, games, Method::GET, &path, None).await
        };
        let (_, page) = listed("").await;
        assert_eq!(
            (&page["total"], &page["items"][0]["id"]),
            (&json!(2), &json!(id))
        );
        let (_, page) = listed("?filter[outcome]=success&per_page=1").await;
        assert_eq!(
            (&page["total"], &page["items"][0]["id"]),
            (&json!(1), &json!("run-games"))
        );
        let (status, _) = listed("?filter[outcome]=great").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        rig.token.cancel();
    })
    .await;
}

/// Holds a write transaction while it reports so often.
struct Writer(gw_db::Db, i64);

impl Job for Writer {
    fn name(&self) -> &'static str {
        "test.writer"
    }
    fn description(&self) -> &'static str {
        "Reports inside a transaction"
    }
    fn schedule(&self) -> Schedule {
        Schedule::Interval(Duration::from_hours(1))
    }
    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            ctx.progress.stage("before", None);
            let (progress, steps) = (ctx.progress.clone(), self.1);
            self.0
                .tx(move |_| {
                    Box::pin(async move {
                        // Long enough for many writes of the progress, which all have to wait.
                        for _ in 0..steps {
                            progress.stage("inside", None);
                            progress.advance(1);
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                        Ok::<_, gw_db::DbError>(())
                    })
                })
                .await?;
            Ok(JobReport::new("written"))
        })
    }
}

fn scheduler_of(
    db: &gw_db::Db,
    job: impl Job + 'static,
    options: SchedulerOptions,
) -> JobScheduler {
    JobScheduler::new(
        vec![Arc::new(job)],
        Arc::new(SqlJobRunRepo::new(db.clone())),
        Arc::new(SystemClock),
        TimeZone::UTC,
        CancellationToken::new(),
        options,
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_reports_from_inside_a_write_transaction() {
    with_each_backend(|db, _| async move {
        let options = SchedulerOptions {
            progress_every: Duration::from_millis(1),
            ..SchedulerOptions::default()
        };
        let jobs = scheduler_of(&db, Writer(db.clone(), 50), options);
        let id = jobs.trigger("test.writer").await.unwrap();
        tokio::time::timeout(Duration::from_secs(60), jobs.join())
            .await
            .expect("the job waits for itself");
        let run = jobs.run(&id).await.unwrap();
        assert_eq!(
            (run.outcome.as_str(), run.message.as_str()),
            ("success", "written")
        );
        assert_eq!(
            (run.stage.as_str(), run.done, run.log_lines),
            ("inside", 1, 52)
        );
        assert_eq!(jobs.log(&id, 0, 1000).await.unwrap().lines.len(), 52);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_may_write_for_longer_than_its_lease_holds() {
    with_each_backend(|db, _| async move {
        // The lease of a job that holds the only writer of SQLite is not renewed all that time.
        let options = SchedulerOptions {
            lease: LeaseTimes {
                renew_every: Duration::from_millis(100),
                hold_for: Duration::from_millis(1500),
                free_after: Duration::from_secs(3),
                ..LeaseTimes::of(&db)
            },
            ..SchedulerOptions::default()
        };
        let jobs = scheduler_of(&db, Writer(db.clone(), 1000), options);
        let id = jobs.trigger("test.writer").await.unwrap();
        tokio::time::timeout(Duration::from_secs(90), jobs.join())
            .await
            .expect("the job ends");
        let run = jobs.run(&id).await.unwrap();
        assert_eq!(
            (run.outcome.as_str(), run.message.as_str()),
            ("success", "written")
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_run_of_a_killed_server_ends_and_the_job_is_free() {
    with_each_backend(|db, _| async move {
        let options = SchedulerOptions {
            sweep_every: Duration::from_millis(20),
            lease: LeaseTimes {
                renew_every: Duration::from_millis(50),
                hold_for: Duration::from_millis(300),
                free_after: Duration::from_millis(600),
                ..LeaseTimes::of(&db)
            },
            progress_every: Duration::from_millis(10),
            ..SchedulerOptions::default()
        };
        let repo = SqlJobRunRepo::new(db.clone());
        // What a server leaves behind that was killed in the middle of a run.
        let id = gw_db::new_id();
        let run = JobRunRow {
            id: id.clone(),
            job: "test.games".to_owned(),
            started_at: "2026-01-01T00:00:00.000Z".to_owned(),
            outcome: outcome::RUNNING.to_owned(),
            trigger_kind: "schedule".to_owned(),
            ..JobRunRow::default()
        };
        assert!(repo.claim_lease("test.games", "killed", &id).await.unwrap());
        repo.insert_run(&run).await.unwrap();
        let line = JobLogRow {
            seq: 1,
            at: run.started_at.clone(),
            level: "info".to_owned(),
            text: "store details".to_owned(),
        };
        let progress = JobProgressRow {
            stage: "store details".to_owned(),
            counters: "{}".to_owned(),
            log_lines: 1,
            at: run.started_at.clone(),
            ..JobProgressRow::default()
        };
        assert!(repo.log().save(&id, &progress, &[line]).await.unwrap());

        let jobs = scheduler_of(&db, Games, options);
        jobs.start().await;
        assert_eq!(jobs.run(&id).await.unwrap().outcome, "running");
        assert!(jobs.trigger("test.games").await.is_err());
        let run = eventually(|| async {
            let run = jobs.run(&id).await.unwrap();
            (run.outcome != "running").then_some(run)
        })
        .await;
        assert_eq!(
            (run.outcome.as_str(), run.message.as_str()),
            ("interrupted", "the server stopped during this run")
        );
        let log = jobs.log(&id, 0, 1000).await.unwrap().lines;
        assert_eq!((log.len(), log[1].text.as_str()), (2, run.message.as_str()));
        let next = jobs.trigger("test.games").await.unwrap();
        jobs.cancel(&next).await.unwrap();
        eventually(|| async {
            (jobs.run(&next).await.unwrap().outcome == "canceled").then_some(())
        })
        .await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn overrides_and_enablement_are_stored_audited_and_reversible() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let world = &rig.world;
        let patch = |body: Value| call(world, Who::Admin, Method::PATCH, QUICK, Some(body));

        let (status, view) = patch(json!({ "schedule": "every 15m", "enabled": false })).await;
        assert_eq!(status, StatusCode::OK, "{view}");
        assert_eq!(view["schedule"], "every 15m");
        assert_eq!(view["default_schedule"], "every 1h");
        assert_eq!(
            (view["overridden"].clone(), view["enabled"].clone()),
            (json!(true), json!(false))
        );

        // Omitting the schedule keeps it; null restores the default.
        let (_, view) = patch(json!({ "enabled": true })).await;
        assert_eq!(
            (view["schedule"].as_str(), view["enabled"].clone()),
            (Some("every 15m"), json!(true))
        );
        let (_, view) = patch(json!({ "schedule": null })).await;
        assert_eq!(
            (view["schedule"].as_str(), view["overridden"].clone()),
            (Some("every 1h"), json!(false))
        );

        for bad in [
            json!({}),
            json!({ "schedule": "every 1s" }),
            json!({ "schedule": "daily 99:00" }),
            json!({ "unknown": 1 }),
            json!({ "enabled": "yes" }),
        ] {
            let (status, body) = patch(bad.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
        }
        let updates = world
            .app
            .audit
            .actions()
            .into_iter()
            .filter(|a| *a == "job.update")
            .count();
        assert_eq!(updates, 3);

        // A disabled job still runs when triggered by hand.
        let (_, _) = patch(json!({ "enabled": false })).await;
        let (status, _) = call(world, Who::Admin, Method::POST, QUICK_RUN, None).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        rig.scheduler.join().await;
        let view = rig.scheduler.get("test.quick").await.unwrap();
        assert_eq!(view.last_run.unwrap().outcome, "success");
        rig.token.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_session_cleanup_job_removes_expired_sessions() {
    with_each_backend(|db, _| async move {
        let app = auth_support::TestApp::new(db.clone());
        let (_, password) = app.user("cleanup-login", false).await;
        let (reply, cookie) = app.login("cleanup-login", &password, 5).await;
        assert!(cookie.is_some(), "{:?}", reply.status);
        assert_eq!(all_sessions(&db).await.len(), 1);

        let config = Arc::clone(&app.state.config);
        let deps = JobDeps::new(db.clone(), config, Arc::clone(&app.state.auth)).unwrap();
        let token = CancellationToken::new();
        let scheduler = JobScheduler::production(&deps, token.clone()).unwrap();

        // A live session survives the job.
        scheduler.trigger("sessions.cleanup").await.unwrap();
        scheduler.join().await;
        assert_eq!(all_sessions(&db).await.len(), 1);

        set_all_sessions(&db, "absolute_expiry", "2020-01-01T00:00:00.000Z").await;
        let scheduler = JobScheduler::production(&deps, token.clone()).unwrap();
        scheduler.trigger("sessions.cleanup").await.unwrap();
        scheduler.join().await;
        assert_eq!(all_sessions(&db).await.len(), 0);
        let view = scheduler.get("sessions.cleanup").await.unwrap();
        let last = view.last_run.unwrap();
        assert_eq!(last.outcome, "success");
        assert!(last.message.starts_with("1 sessions"), "{}", last.message);
        assert_eq!(view.schedule, "every 15m");

        let prune = scheduler.get("jobs.prune").await.unwrap();
        assert_eq!(prune.schedule, "daily 04:00");
    })
    .await;
}

#[test]
fn the_daily_time_and_timezone_are_validated_at_config_load() {
    let load = |pairs: &[(&str, &str)]| {
        ServerConfig::load_with_env(
            None,
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
        )
    };
    let config = load(&[]).unwrap();
    assert_eq!(
        (
            config.jobs.daily_time.as_str(),
            config.jobs.timezone.as_str()
        ),
        ("04:00", "UTC")
    );
    let config = load(&[
        ("GW__JOBS__DAILY_TIME", "\"23:30\""),
        ("GW__JOBS__TIMEZONE", "Europe/Berlin"),
    ])
    .unwrap();
    assert_eq!(config.jobs.daily_time, "23:30");
    for (key, value) in [
        ("GW__JOBS__DAILY_TIME", "\"24:00\""),
        ("GW__JOBS__DAILY_TIME", "\"4:00\""),
        ("GW__JOBS__DAILY_TIME", "\"soon\""),
        ("GW__JOBS__TIMEZONE", "Mars/Olympus"),
        ("GW__JOBS__TIMEZONE", "../etc/localtime"),
    ] {
        let error = load(&[(key, value)]).unwrap_err().to_string();
        assert!(error.contains("jobs."), "{key}={value}: {error}");
    }
}
