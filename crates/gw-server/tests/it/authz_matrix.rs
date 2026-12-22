//! The authorization matrix: every route of the server API is called as every kind of principal
//! against its own, another and a nonexistent entity, and each answer is checked against what
//! the route is meant to need.
//!
//! `EXPECTED` (in `tests/support/authz_expected.rs`) lists every route with its intended
//! access. The matrix fails when a router route has no row there (so a new route cannot be
//! missed), when a row has no route, when the intended access differs from the router's own
//! policy, and when any answer differs from the derived expectation.
//!
//! The matrix proves the guard and the handlers' authorization, not the happy path: the seeded
//! hosts, servers and profiles are known to the scope lookups but have no rows behind them, so
//! an allowed caller usually gets a handler answer such as 404 or a validation error. The
//! feature modules carry the allow rows with real data and exact statuses.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../support/authz_expected.rs"]
mod expected;

use crate::authz::{Case, Ctx, Relation, Who, World, case};
use crate::harness::with_each_backend;
use crate::woven_support::rig;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::http::{Method, StatusCode};
use expected::{EXPECTED, Need, Row};
use gw_db::repo::job_runs::SqlJobRunRepo;
use gw_db::repo::roles::{RoleRepo, SqlRoleRepo};
use gw_server::email::EmailService;
use gw_server::jobs::{JobRegistry, JobScheduler, SchedulerOptions, SystemClock};
use gw_server::rbac::Policy;
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

/// What an answer must look like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Want {
    /// 401.
    Unauthorized,
    /// 403 or 404.
    Denied,
    /// 403 or 404, or a validation answer that came before the entity check (400, 415, 422).
    Refused,
    /// The guard let the caller through: anything but 401, 403 and 500.
    Reached,
    /// A signed-in caller was not turned away as anonymous and nothing broke: anything but 401
    /// and 500. A bearer token may be refused on a route meant for browser sessions.
    Authenticated,
    /// Nothing broke: anything but 500.
    Alive,
}

impl Want {
    fn accepts(self, status: StatusCode) -> bool {
        let code = status.as_u16();
        match self {
            Self::Unauthorized => code == 401,
            Self::Denied => matches!(code, 403 | 404),
            Self::Refused => matches!(code, 400 | 403 | 404 | 415 | 422),
            Self::Reached => !matches!(code, 401 | 403 | 500),
            Self::Authenticated => !matches!(code, 401 | 500),
            Self::Alive => code != 500,
        }
    }

    /// Whether this turns the caller away.
    fn is_deny(self) -> bool {
        matches!(self, Self::Unauthorized | Self::Denied | Self::Refused)
    }

    /// Whether this lets the caller reach the handler.
    fn is_allow(self) -> bool {
        matches!(self, Self::Reached | Self::Authenticated)
    }
}

/// The principals the matrix calls every route as, Admin last so that rows acting on the
/// caller's own account cannot disturb the others.
const PRINCIPALS: [Who; 8] = [
    Who::Anonymous,
    Who::Woven,
    Who::Disabled,
    Who::Unrelated,
    Who::Owner,
    Who::ServiceAccount,
    Who::Operator,
    Who::Admin,
];

/// Routes where an id that does not exist still answers success, with the reason.
const SUCCEEDS_FOR_UNKNOWN_IDS: &[(&str, &str, &str)] = &[];

/// A route's path with the parameters bound to the world's placeholders.
#[derive(Debug, Clone, Copy)]
struct Bound {
    template: &'static str,
    /// Names an entity the world seeds, so own, other and unknown ids differ.
    world: bool,
    /// Names an entity of a kind that verbs are scoped to.
    scoped_entity: bool,
    /// Has a parameter that no seeded entity can satisfy.
    fabricated: bool,
}

fn bind(path: &str) -> Bound {
    let mut previous = "";
    let mut template = String::new();
    let (mut world, mut scoped_entity, mut fabricated) = (false, false, false);
    for segment in path.split('/').skip(1) {
        template.push('/');
        let placeholder = match (segment, previous) {
            ("{role_id}", _) | ("{id}", "roles") => Some(("{role}", false)),
            ("{token_id}", _) | ("{id}", "tokens") => Some(("{token}", false)),
            ("{id}", "users") => Some(("{user}", false)),
            ("{id}", "grants") => Some(("{grant}", true)),
            ("{id}", "hosts") => Some(("{host}", true)),
            ("{id}", "servers") => Some(("{server}", true)),
            ("{id}", "profiles") => Some(("{profile}", true)),
            ("{id}", "service-accounts") => Some(("{service}", false)),
            _ => None,
        };
        match placeholder {
            Some((name, scoped)) => {
                template.push_str(name);
                world = true;
                scoped_entity |= scoped;
            }
            None if segment.starts_with('{') => {
                template.push_str("018f0000-0000-7000-8000-0000000000ff");
                fabricated = true;
            }
            None => template.push_str(segment),
        }
        previous = segment;
    }
    Bound {
        template: Box::leak(template.into_boxed_str()),
        world,
        scoped_entity,
        fabricated,
    }
}

/// The global verbs each principal holds, read from the roles in the database.
struct Verbs {
    held: BTreeMap<&'static str, BTreeSet<String>>,
}

impl Verbs {
    async fn load(world: &World) -> Self {
        let roles = SqlRoleRepo::new(world.db().clone());
        let mut held = BTreeMap::new();
        for (label, id) in [
            ("operator", &world.operator.0.id),
            ("owner", &world.owner.0.id),
            ("unrelated", &world.unrelated.0.id),
        ] {
            let verbs = roles.verbs_of_user(id).await.unwrap();
            held.insert(label, verbs.into_iter().collect());
        }
        // The service account's token carries only these verbs, whatever else its role holds.
        let role: BTreeSet<String> = roles
            .verbs_of_user(&world.service.id)
            .await
            .unwrap()
            .into_iter()
            .collect();
        let token: BTreeSet<String> = ["host.view", "game.view", "profile.view", "server.view"]
            .iter()
            .map(|v| (*v).to_owned())
            .collect();
        held.insert("service", role.intersection(&token).cloned().collect());
        Self { held }
    }

    /// Whether `who` holds any of `verbs` globally. Admin holds everything.
    fn holds(&self, who: Who, verbs: &[&str]) -> bool {
        let key = match who {
            Who::Admin => return true,
            Who::Operator => "operator",
            Who::Owner => "owner",
            Who::Unrelated => "unrelated",
            Who::ServiceAccount => "service",
            _ => return false,
        };
        verbs.iter().any(|v| self.held[key].contains(*v))
    }
}

/// What `who` must get from `row` when the path's entities stand in `relation` to it.
fn want(row: &Row, bound: Bound, who: Who, relation: Relation, verbs: &Verbs) -> Want {
    let signed_out = matches!(who, Who::Anonymous | Who::Woven | Who::Disabled);
    match row.need {
        Need::Public => Want::Alive,
        _ if signed_out => Want::Unauthorized,
        Need::PublicBySetting | Need::Session => Want::Authenticated,
        Need::Mine => match (who, relation) {
            (Who::ServiceAccount, _) | (_, Relation::Own) => Want::Authenticated,
            _ => Want::Denied,
        },
        Need::Global(needed) => match (verbs.holds(who, needed), who) {
            (true, Who::ServiceAccount) => Want::Authenticated,
            (true, _) => Want::Reached,
            (false, _) => Want::Denied,
        },
        Need::Scoped(needed) => {
            let global = verbs.holds(who, needed);
            match (who, global, bound.scoped_entity, relation) {
                (Who::ServiceAccount, true, ..) => Want::Authenticated,
                (Who::Admin, ..) | (_, true, ..) | (Who::Owner, _, true, Relation::Own) => {
                    Want::Reached
                }
                // The route filters, or checks an entity named in the request.
                (_, _, false, _) => Want::Authenticated,
                (_, false, true, _) => Want::Refused,
            }
        }
    }
}

/// The number of shards the answer check is split into; nextest runs them concurrently.
const SHARDS: usize = 10;

/// The shard that checks the route at `position` in `EXPECTED`.
fn shard_of(position: usize) -> usize {
    position % SHARDS
}

/// One request of the matrix.
struct Request {
    /// Position of the route in `EXPECTED`.
    position: usize,
    row: &'static Row,
    bound: Bound,
    who: Who,
    relation: Relation,
    want: Want,
}

fn requests(verbs: &Verbs) -> Vec<Request> {
    let mut all = Vec::new();
    for who in PRINCIPALS {
        for (position, row) in EXPECTED.iter().enumerate() {
            let bound = bind(row.path);
            let signed_in = !matches!(who, Who::Anonymous | Who::Woven | Who::Disabled);
            // The guard turns away a caller without a global verb before it reads the path, so
            // other and unknown entities add nothing for it.
            let turned_away_at_the_guard = matches!(row.need, Need::Global(_))
                && want(row, bound, who, Relation::Own, verbs) == Want::Denied;
            let relations: &[Relation] = if bound.world && signed_in && !turned_away_at_the_guard {
                &[Relation::Own, Relation::Other, Relation::Unknown]
            } else {
                &[Relation::Own]
            };
            for relation in relations {
                all.push(Request {
                    position,
                    row,
                    bound,
                    who,
                    relation: *relation,
                    want: want(row, bound, who, *relation, verbs),
                });
            }
        }
    }
    all
}

fn empty_body(_: &Ctx) -> Value {
    json!({})
}

fn as_case(request: &Request) -> Case {
    let row = request.row;
    let built = case(
        row.method.clone(),
        request.bound.template,
        request.who,
        request.relation,
        StatusCode::OK,
    );
    if matches!(row.method, Method::POST | Method::PUT | Method::PATCH) {
        built.with_body(empty_body)
    } else {
        built
    }
}

#[test]
fn every_router_route_has_a_matrix_row_and_the_same_policy() {
    let (_, table) = gw_server::api::router().into_parts();
    let served: BTreeMap<(String, String), Policy> = table
        .specs()
        .iter()
        .map(|s| ((s.method.to_string(), s.path.clone()), s.policy))
        .collect();
    let rows: BTreeMap<(String, String), &Row> = EXPECTED
        .iter()
        .map(|r| ((r.method.to_string(), r.path.to_owned()), r))
        .collect();
    assert_eq!(rows.len(), EXPECTED.len(), "a route has two matrix rows");
    assert!(served.len() > 200, "the route table looks empty");

    let missing: Vec<_> = served.keys().filter(|k| !rows.contains_key(*k)).collect();
    assert!(
        missing.is_empty(),
        "routes without a matrix row (add them to tests/support/authz_expected.rs): {missing:?}"
    );
    let stale: Vec<_> = rows.keys().filter(|k| !served.contains_key(*k)).collect();
    assert!(stale.is_empty(), "matrix rows without a route: {stale:?}");

    let mut differing = Vec::new();
    for (key, policy) in &served {
        let need = rows[key].need;
        let actual = policy.describe();
        let agrees = match need {
            Need::Session | Need::Mine => actual.starts_with("authenticated"),
            other => actual == other.policy_text(),
        };
        if !agrees {
            differing.push(format!(
                "{key:?}: the router says `{actual}`, the matrix says {need:?}"
            ));
        }
    }
    assert!(differing.is_empty(), "{differing:#?}");
}

#[test]
fn the_unknown_id_exceptions_name_real_routes() {
    for (method, path, why) in SUCCEEDS_FOR_UNKNOWN_IDS {
        assert_ne!(*why, "");
        assert!(
            EXPECTED
                .iter()
                .any(|r| r.method.as_str() == *method && r.path == *path),
            "{method} {path} is not a route"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_route_has_deny_allow_and_hidden_rows() {
    with_each_backend(|db, _| async move {
        let world = World::new(db).await;
        let verbs = Verbs::load(&world).await;
        let all = requests(&verbs);
        println!(
            "{} routes, {} principals, {} rows",
            EXPECTED.len(),
            PRINCIPALS.len(),
            all.len()
        );
        let mut problems = Vec::new();
        for row in EXPECTED {
            let rows: Vec<&Request> = all.iter().filter(|r| std::ptr::eq(r.row, row)).collect();
            let label = format!("{} {}", row.method, row.path);
            if row.need != Need::Public && !rows.iter().any(|r| r.want.is_deny()) {
                problems.push(format!("{label}: no deny row"));
            }
            if row.need != Need::Public && !rows.iter().any(|r| r.want.is_allow()) {
                problems.push(format!("{label}: no allow row"));
            }
            let bound = bind(row.path);
            if bound.world && !rows.iter().any(|r| r.relation == Relation::Unknown) {
                problems.push(format!("{label}: no row for an unknown entity"));
            }
            // A verb every account holds globally (such as viewing profiles) hides nothing.
            let everyone_holds =
                matches!(row.need, Need::Scoped(v) if verbs.holds(Who::Unrelated, v));
            if bound.scoped_entity
                && matches!(row.need, Need::Scoped(_))
                && !everyone_holds
                && !rows.iter().any(|r| r.want == Want::Refused)
            {
                problems.push(format!("{label}: no hidden row for an unrelated caller"));
            }
        }
        assert!(problems.is_empty(), "{problems:#?}");
    })
    .await;
}

/// Ids of entities the principal has no access to; they must not appear in a success body.
fn forbidden_ids(world: &World, who: Who) -> Vec<String> {
    let e = &world.entities;
    let other = [&e.host_other, &e.server_other, &e.profile_other];
    let own = [&e.host_own, &e.server_own, &e.profile_own];
    match who {
        Who::Owner => other.iter().map(|s| (*s).clone()).collect(),
        Who::Unrelated => other
            .iter()
            .chain(own.iter())
            .map(|s| (*s).clone())
            .collect(),
        _ => Vec::new(),
    }
}

/// A world with the secrets, settings, Woven and server subsystems running, so routes reach
/// their handlers instead of answering that a subsystem is missing.
async fn full_world(db: gw_db::Db) -> World {
    let (mut world, settings) = rig(db.clone()).await;
    let state = gw_server::servers::start(world.app.state.clone()).unwrap();
    let store = Arc::clone(state.secrets.as_ref().unwrap());
    let email = EmailService::new(db.clone(), store, settings, None);
    let scheduler = Arc::new(JobScheduler::new(
        JobRegistry::new().into_jobs().unwrap(),
        Arc::new(SqlJobRunRepo::new(db)),
        Arc::new(SystemClock),
        TimeZone::UTC,
        CancellationToken::new(),
        SchedulerOptions::default(),
    ));
    world.app.state = state.with_email(email).with_jobs(scheduler);
    world
}

/// Calls every request of the routes in `shard` and checks each answer. A request keeps its
/// position in the whole matrix so that its client address stays unique across shards.
async fn check_shard(shard: usize) {
    with_each_backend(|db, _| async move {
        let world = full_world(db).await;
        let verbs = Verbs::load(&world).await;
        let all = requests(&verbs);
        assert!(
            all.len() > 1500,
            "the matrix looks too small: {}",
            all.len()
        );
        let total = all.len();

        let mut failures = Vec::new();
        for (index, request) in all.iter().enumerate() {
            if shard_of(request.position) != shard {
                continue;
            }
            let (status, body) = world.send(&as_case(request), index).await;
            let label = format!(
                "{} {} as {:?} ({:?})",
                request.row.method, request.row.path, request.who, request.relation
            );
            if !request.want.accepts(status) {
                failures.push(format!(
                    "{label}: wanted {:?}, got {status} {body}",
                    request.want
                ));
                continue;
            }
            let public = matches!(request.row.need, Need::Public | Need::PublicBySetting);
            let fabricated = request.relation == Relation::Unknown || request.bound.fabricated;
            let excused = SUCCEEDS_FOR_UNKNOWN_IDS
                .iter()
                .any(|(m, p, _)| request.row.method.as_str() == *m && request.row.path == *p);
            if status.is_success() && fabricated && !excused && !public && request.want.is_allow() {
                failures.push(format!(
                    "{label}: succeeded for an id that does not exist: {status} {body}"
                ));
            }
            if status.is_success() && !public {
                let text = body.to_string();
                for id in forbidden_ids(&world, request.who) {
                    if text.contains(&id) {
                        failures.push(format!(
                            "{label}: the answer names {id}, which the caller cannot see"
                        ));
                    }
                }
            }
        }
        assert!(
            failures.is_empty(),
            "{} of {total} rows failed: {failures:#?}",
            failures.len()
        );
    })
    .await;
}

macro_rules! shards {
    ($($name:ident: $n:expr),+ $(,)?) => {
        $(
            #[tokio::test(flavor = "multi_thread")]
            async fn $name() {
                check_shard($n).await;
            }
        )+
    };
}

shards!(
    every_route_answers_every_principal_as_declared_shard_0: 0,
    every_route_answers_every_principal_as_declared_shard_1: 1,
    every_route_answers_every_principal_as_declared_shard_2: 2,
    every_route_answers_every_principal_as_declared_shard_3: 3,
    every_route_answers_every_principal_as_declared_shard_4: 4,
    every_route_answers_every_principal_as_declared_shard_5: 5,
    every_route_answers_every_principal_as_declared_shard_6: 6,
    every_route_answers_every_principal_as_declared_shard_7: 7,
    every_route_answers_every_principal_as_declared_shard_8: 8,
    every_route_answers_every_principal_as_declared_shard_9: 9,
);

/// The shard functions above must be exactly one per shard, and together they must check every
/// route once.
#[test]
fn the_shards_cover_every_route_exactly_once() {
    let source = include_str!("authz_matrix.rs");
    let declared = source
        .matches("every_route_answers_every_principal_as_declared_shard_")
        .count();
    // One declaration line per shard.
    assert_eq!(declared, SHARDS + 1, "a shard has no test or one too many");
    let mut checked = vec![0_usize; EXPECTED.len()];
    for shard in 0..SHARDS {
        for (position, count) in checked.iter_mut().enumerate() {
            if shard_of(position) == shard {
                *count += 1;
            }
        }
    }
    assert!(
        checked.iter().all(|c| *c == 1),
        "a route is not in exactly one shard"
    );
    for shard in 0..SHARDS {
        assert!(
            (0..EXPECTED.len()).any(|p| shard_of(p) == shard),
            "shard {shard} has no route"
        );
    }
}
