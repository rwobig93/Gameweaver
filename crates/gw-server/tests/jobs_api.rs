//! Job administration API: allow, deny and not-found rows, manual runs with their audit
//! events, overrides, the built-in cleanup job and configuration validation.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;

use std::sync::Arc;

use auth_support::{Call, all_sessions, set_all_sessions};
use authz::{Case, Ctx, Relation, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::repo::job_runs::SqlJobRunRepo;
use gw_db::repo::roles::USER_ROLE_ID;
use gw_server::config::ServerConfig;
use gw_server::jobs::{
    Job, JobContext, JobDeps, JobFuture, JobRegistry, JobReport, JobScheduler, Schedule,
    SchedulerOptions, SystemClock,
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
    let (open, started) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let mut registry = JobRegistry::new();
    registry.add(Quick);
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
    vec![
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
