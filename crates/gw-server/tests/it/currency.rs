//! The server tokens currency: the ledger arithmetic, create charges that never overdraw,
//! refunds that happen once, ownership transfers, validation and the route policies.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_session, woven_support};

use std::sync::Arc;

use auth_support::Call;
use authz::Relation::{Other, Own, Unknown};
use authz::{Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::currency::{
    CurrencyRepo, KIND_ADMIN_ADJUST, KIND_CREATE, KIND_DELETE_REFUND, KIND_GRANT, KIND_TRANSFER_IN,
    KIND_TRANSFER_OUT, SqlCurrencyRepo,
};
use gw_db::repo::game_servers::{GameServerRepo, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::grants::{GrantRepo, SqlGrantRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_protocol::command::CommandKind;
use gw_protocol::event::Outcome;
use gw_server::currency::ledger::{ENTITY_SERVER, Entry, Ledger, LedgerError};
use gw_server::error::ApiError;
use gw_server::rbac::{Authz, EffectiveGrants};
use gw_server::servers::ownership::ServerTransfer;
use harness::with_each_backend;
use serde_json::{Value, json};
use woven_session::{FakeWoven, Identity, hello, serve};
use woven_support::rig;

const GAME: &str = "00000000-0000-7000-8000-0000000000c1";
const SERVERS: &str = "/api/v1/servers";
const OLD: &str = "2020-01-01T00:00:00.000Z";

fn definition() -> Value {
    json!({
        "schema_version": 1,
        "launch": [{ "key": "server", "executable": "bin/server", "args": ["-port", "{{gw.game_port}}"] }],
        "ports": { "ports": [{ "role": "game", "protocol": "udp" }] }
    })
}

async fn setup(db: Db) -> World {
    let (mut world, _) = rig(db.clone()).await;
    let game = GameRow {
        id: GAME.to_owned(),
        name: "Currency Game".into(),
        slug: "currency-game".into(),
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
    };
    let profile = ProfileRow {
        id: gw_db::new_id(),
        game_id: GAME.to_owned(),
        kind: "default".into(),
        name: "default currency".into(),
        owner_id: None,
        allow_auto_delete: false,
        origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
        review_required: false,
        definition_json: definition().to_string(),
        schema_version: 1,
        version: 1,
        created_at: OLD.into(),
        updated_at: OLD.into(),
    };
    let (games, profiles) = (
        SqlGameRepo::new(db.clone()),
        SqlProfileRepo::new(db.clone()),
    );
    db.tx(move |tx| {
        Box::pin(async move {
            games.create_in(tx, &game).await?;
            profiles.create_in(tx, &profile).await
        })
    })
    .await
    .unwrap();
    woven_support::add_game_file(&db, GAME).await;
    world.app.state = gw_server::servers::start(world.app.state.clone()).unwrap();
    world
}

async fn send(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut call = Call::new(method, path).ip(85);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

async fn settings(world: &World, values: Value) {
    let (status, body) = send(
        world,
        Who::Admin,
        Method::PATCH,
        "/api/v1/settings",
        Some(values),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

async fn statement(world: &World, who: Who) -> Value {
    let (status, body) = send(world, who, Method::GET, "/api/v1/me/currency", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn kinds(statement: &Value) -> Vec<String> {
    statement["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_owned())
        .collect()
}

async fn create(world: &World, host: &str, name: &str) -> (StatusCode, Value) {
    send(
        world,
        Who::Admin,
        Method::POST,
        SERVERS,
        Some(json!({ "name": name, "host_id": host, "game_id": GAME })),
    )
    .await
}

/// Turn the currency on with a cost of 2 for the game, and give `extra` to every account in
/// `users` on top of the starting balance of 3.
async fn charge_two(world: &World, users: &[&str], extra: i64) {
    settings(
        world,
        json!({ "currency.enabled": true, "currency.charge_own_hosts": true }),
    )
    .await;
    let cost = format!("/api/v1/games/{GAME}/currency-cost");
    let (status, body) = send(
        world,
        Who::Admin,
        Method::PUT,
        &cost,
        Some(json!({ "cost": 2 })),
    )
    .await;
    assert!(status.is_success(), "{body}");
    for user in users {
        let (status, body) = send(
            world,
            Who::Admin,
            Method::POST,
            &format!("/api/v1/users/{user}/currency/adjust"),
            Some(json!({ "amount": extra })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
}

/// A server on `host` that the admin owns and paid for.
async fn paid_server(world: &World, host: &str, name: &str) -> String {
    let (status, created) = create(world, host, name).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    created["server"]["id"].as_str().unwrap().to_owned()
}

/// The owner of `server`, which the grant and the server row must agree on.
async fn owner_of(db: &Db, server: &str) -> String {
    let row = SqlGameServerRepo::new(db.clone())
        .get(server)
        .await
        .unwrap();
    let grant = SqlGrantRepo::new(db.clone())
        .owner_of("server", server)
        .await
        .unwrap();
    assert_eq!(
        row.owner_id, grant,
        "the server row and the owner grant agree"
    );
    grant.expect("an owner")
}

/// Check a transfer by the admin without running it.
async fn checked<'a>(
    world: &'a World,
    admin: &'a Authz,
    server: &str,
    to: &str,
) -> ServerTransfer<'a> {
    let row = SqlGameServerRepo::new(world.db().clone())
        .get(server)
        .await
        .unwrap();
    let ip = "192.0.2.9".parse().unwrap();
    ServerTransfer::check(&world.app.state, admin, row, to, ip)
        .await
        .unwrap()
}

async fn admin_authz(world: &World) -> Authz {
    let admin = &world.admin.0;
    let grants = EffectiveGrants::load(world.db(), &admin.id).await.unwrap();
    Authz::for_user(admin, Arc::new(grants))
}

fn recorded(world: &World, action: &str) -> usize {
    let actions = world.app.audit.actions();
    actions.iter().filter(|a| **a == action).count()
}

async fn ledger_matches_balance(db: &Db, user: &str) -> i64 {
    let repo = SqlCurrencyRepo::new(db.clone());
    let balance = repo.balance(user).await.unwrap().unwrap_or(0);
    let sum = repo.ledger_sum(user).await.unwrap().unwrap_or(0);
    assert_eq!(sum, balance, "the ledger sums to the balance of {user}");
    assert!(balance >= 0);
    balance
}

fn entry(user: &str, kind: &'static str, entity: &str, amount: i64) -> Entry {
    Entry {
        user_id: user.to_owned(),
        kind,
        entity_type: ENTITY_SERVER.to_owned(),
        entity_id: entity.to_owned(),
        amount,
        refund_of: None,
        actor_id: None,
        note: String::new(),
    }
}

/// A deterministic generator so a failing run repeats.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_ledger_always_sums_to_the_balance() {
    with_each_backend(|db, _| async move {
        let world = World::new(db.clone()).await;
        let users = [
            world.admin.0.id.clone(),
            world.owner.0.id.clone(),
            world.unrelated.0.id.clone(),
        ];
        let ledger = Ledger::new(db.clone());
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let mut servers: Vec<String> = Vec::new();
        for step in 0..80 {
            let user = users[usize::try_from(rng.below(3)).unwrap()].clone();
            let amount = i64::try_from(rng.below(7)).unwrap() + 1;
            let (l, u) = (ledger.clone(), user.clone());
            match rng.below(4) {
                0 => {
                    let signed = if rng.below(2) == 0 { amount } else { -amount };
                    let result = ledger
                        .transaction(move |tx| {
                            Box::pin(async move { l.adjust_in(tx, &u, signed, None, "", 3).await })
                        })
                        .await;
                    assert!(
                        matches!(result, Ok(_) | Err(LedgerError::Insufficient)),
                        "{result:?}"
                    );
                }
                1 => {
                    let server = format!("server-{step}");
                    let id = server.clone();
                    let result = ledger
                        .transaction(move |tx| {
                            Box::pin(async move {
                                l.open_in(tx, &u, 3).await?;
                                l.apply_in(tx, &entry(&u, KIND_CREATE, &id, -amount)).await
                            })
                        })
                        .await;
                    if result.is_ok() {
                        servers.push(server);
                    } else {
                        assert!(matches!(result, Err(LedgerError::Insufficient)));
                    }
                }
                2 if !servers.is_empty() => {
                    let at = usize::try_from(rng.below(servers.len() as u64)).unwrap();
                    let server = servers[at].clone();
                    ledger
                        .transaction(move |tx| {
                            Box::pin(
                                async move { l.refund_in(tx, ENTITY_SERVER, &server, None).await },
                            )
                        })
                        .await
                        .unwrap();
                }
                _ if !servers.is_empty() => {
                    let at = usize::try_from(rng.below(servers.len() as u64)).unwrap();
                    let server = servers[at].clone();
                    let result = ledger
                        .transaction(move |tx| {
                            Box::pin(async move {
                                l.move_charge_in(tx, ENTITY_SERVER, &server, &u, None, 3)
                                    .await
                            })
                        })
                        .await;
                    assert!(
                        matches!(result, Ok(_) | Err(LedgerError::Insufficient)),
                        "{result:?}"
                    );
                }
                _ => {}
            }
            for user in &users {
                ledger_matches_balance(&db, user).await;
            }
        }
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn amounts_outside_the_range_and_balances_near_the_limit_never_wrap() {
    with_each_backend(|db, _| async move {
        let world = World::new(db.clone()).await;
        let user = world.owner.0.id.clone();
        let ledger = Ledger::new(db.clone());
        for bad in [0, 1_000_001, -1_000_001, i64::MAX, i64::MIN] {
            let (l, u) = (ledger.clone(), user.clone());
            let result = ledger
                .transaction(move |tx| {
                    Box::pin(
                        async move { l.apply_in(tx, &entry(&u, KIND_ADMIN_ADJUST, "", bad)).await },
                    )
                })
                .await;
            assert!(
                matches!(result, Err(LedgerError::Invalid(_))),
                "{bad}: {result:?}"
            );
        }
        // A balance one short of the largest value takes a credit that fits and refuses one
        // that does not, leaving the balance as it was.
        let start = i64::MAX - 5;
        let (repo, u) = (SqlCurrencyRepo::new(db.clone()), user.clone());
        db.tx(move |tx| {
            Box::pin(async move { repo.open_balance_in(tx, &u, start).await.map(drop) })
        })
        .await
        .unwrap();
        let credit = |amount: i64| {
            let (l, u) = (ledger.clone(), user.clone());
            let ledger = ledger.clone();
            async move {
                ledger
                    .transaction(move |tx| {
                        Box::pin(async move {
                            l.apply_in(tx, &entry(&u, KIND_ADMIN_ADJUST, "", amount))
                                .await
                        })
                    })
                    .await
            }
        };
        assert!(matches!(credit(6).await, Err(LedgerError::Overflow)));
        assert_eq!(
            SqlCurrencyRepo::new(db.clone())
                .balance(&user)
                .await
                .unwrap(),
            Some(start)
        );
        assert!(credit(5).await.is_ok());
        assert_eq!(
            SqlCurrencyRepo::new(db.clone())
                .balance(&user)
                .await
                .unwrap(),
            Some(i64::MAX)
        );
        assert!(matches!(credit(1).await, Err(LedgerError::Overflow)));
        let rows = SqlCurrencyRepo::new(db.clone()).count(&user).await.unwrap();
        assert_eq!(rows, 1, "refused entries leave no ledger row");
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_debits_cannot_overdraw() {
    with_each_backend(|db, _| async move {
        let world = World::new(db.clone()).await;
        let user = world.owner.0.id.clone();
        let ledger = Ledger::new(db.clone());
        let (l, u) = (ledger.clone(), user.clone());
        ledger
            .transaction(move |tx| Box::pin(async move { l.open_in(tx, &u, 5).await }))
            .await
            .unwrap();
        let mut tasks = Vec::new();
        for n in 0..20 {
            let (ledger, user) = (ledger.clone(), user.clone());
            tasks.push(tokio::spawn(async move {
                let l = ledger.clone();
                ledger
                    .transaction(move |tx| {
                        Box::pin(async move {
                            l.apply_in(tx, &entry(&user, KIND_CREATE, &format!("s{n}"), -1))
                                .await
                        })
                    })
                    .await
            }));
        }
        let mut paid = 0;
        for task in tasks {
            match task.await.unwrap() {
                Ok(_) => paid += 1,
                Err(LedgerError::Insufficient) => {}
                Err(other) => panic!("{other:?}"),
            }
        }
        assert_eq!(paid, 5);
        assert_eq!(ledger_matches_balance(&db, &user).await, 0);
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_charge_is_refunded_once_even_when_asked_together() {
    with_each_backend(|db, _| async move {
        let world = World::new(db.clone()).await;
        let user = world.owner.0.id.clone();
        let ledger = Ledger::new(db.clone());
        let (l, u) = (ledger.clone(), user.clone());
        ledger
            .transaction(move |tx| {
                Box::pin(async move {
                    l.open_in(tx, &u, 5).await?;
                    l.apply_in(tx, &entry(&u, KIND_CREATE, "once", -2)).await
                })
            })
            .await
            .unwrap();
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let l = ledger.clone();
            tasks.push(tokio::spawn(async move {
                let inner = l.clone();
                l.transaction(move |tx| {
                    Box::pin(async move { inner.refund_in(tx, ENTITY_SERVER, "once", None).await })
                })
                .await
            }));
        }
        let mut refunded = 0;
        for task in tasks {
            if task.await.unwrap().unwrap().is_some() {
                refunded += 1;
            }
        }
        assert_eq!(refunded, 1);
        assert_eq!(ledger_matches_balance(&db, &user).await, 5);
        world.app.state.shutdown.cancel();
    })
    .await;
}

fn answer_uninstall(mut woven: FakeWoven, server: String) -> tokio::task::JoinHandle<FakeWoven> {
    tokio::spawn(async move {
        loop {
            let command = woven.command().await;
            woven.ack(command.command_id).await;
            woven.result(command.command_id, Outcome::Succeeded).await;
            if let CommandKind::ServerUninstall { server_id, .. } = command.kind
                && server_id.to_string() == server
            {
                return woven;
            }
        }
    })
}

async fn gone(world: &World, id: &str) {
    let deadline = tokio::time::Instant::now() + woven_session::WAIT;
    loop {
        let (status, _) = send(
            world,
            Who::Admin,
            Method::GET,
            &format!("{SERVERS}/{id}"),
            None,
        )
        .await;
        if status == StatusCode::NOT_FOUND {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server was never removed"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

fn refunds(statement: &Value) -> usize {
    kinds(statement)
        .iter()
        .filter(|k| *k == KIND_DELETE_REFUND)
        .count()
}

#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::large_futures)]
async fn creating_charges_and_deleting_refunds_once() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let (port, handle) = serve(&world).await;
        let identity = Identity::enroll(&world, 51).await;
        let woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
        let host = identity.host_id.clone();
        let admin = world.admin.0.id.clone();

        // Off by default: no charge, nothing to show.
        let off = statement(&world, Who::Admin).await;
        assert_eq!(off["enabled"], false);
        assert_eq!(off["entries"], json!([]));
        let (status, body) = create(&world, &host, "Free").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(
            SqlCurrencyRepo::new(db.clone())
                .balance(&admin)
                .await
                .unwrap(),
            None
        );

        settings(
            &world,
            json!({
                "currency.enabled": true,
                "currency.name": "Credits",
                "currency.starting_balance": 3,
                "currency.charge_own_hosts": false
            }),
        )
        .await;
        let game_cost = format!("/api/v1/games/{GAME}/currency-cost");
        let (status, body) = send(&world, Who::Admin, Method::GET, &game_cost, None).await;
        assert_eq!((status, body["cost"].as_i64()), (StatusCode::OK, Some(1)));
        let (status, body) = send(
            &world,
            Who::Admin,
            Method::PUT,
            &game_cost,
            Some(json!({ "cost": 2 })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");

        // The host belongs to the admin, so the admin creates it for free.
        let (status, body) = create(&world, &host, "Own host").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let shown = statement(&world, Who::Admin).await;
        assert_eq!(
            (
                shown["enabled"].clone(),
                shown["name"].clone(),
                shown["balance"].clone()
            ),
            (json!(true), json!("Credits"), json!(3))
        );

        settings(&world, json!({ "currency.charge_own_hosts": true })).await;
        let (status, options) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("/api/v1/servers/create-options?game_id={GAME}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{options}");
        assert_eq!(options["currency"]["balance"], 3);
        let option = options["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["id"] == host)
            .unwrap()
            .clone();
        assert_eq!(
            (option["cost"].clone(), option["affordable"].clone()),
            (json!(2), json!(true))
        );

        let (status, created) = create(&world, &host, "Paid").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{created}");
        let id = created["server"]["id"].as_str().unwrap().to_owned();
        let after = statement(&world, Who::Admin).await;
        assert_eq!(after["balance"], 1);
        assert_eq!(kinds(&after), [KIND_CREATE, KIND_GRANT]);
        assert_eq!(after["entries"][0]["amount"], -2);
        assert_eq!(after["entries"][0]["entity_id"], id.as_str());
        ledger_matches_balance(&db, &admin).await;

        // Unaffordable: refused with 402 and nothing written.
        let (_, options) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("/api/v1/servers/create-options?game_id={GAME}"),
            None,
        )
        .await;
        let option = options["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["id"] == host)
            .unwrap()
            .clone();
        assert_eq!(option["affordable"], false);
        let (status, refused) = create(&world, &host, "Too dear").await;
        assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{refused}");
        assert_eq!(refused["code"], "insufficient_currency");
        assert_eq!(statement(&world, Who::Admin).await["total"], 2);

        // Deleting gives the charge back, once.
        let (status, _) = send(
            &world,
            Who::Admin,
            Method::DELETE,
            &format!("{SERVERS}/{id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let woven = answer_uninstall(woven, id.clone()).await.unwrap();
        gone(&world, &id).await;
        let deadline = tokio::time::Instant::now() + woven_session::WAIT;
        let refunded = loop {
            let shown = statement(&world, Who::Admin).await;
            if refunds(&shown) == 1 {
                break shown;
            }
            assert!(tokio::time::Instant::now() < deadline, "no refund: {shown}");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        assert_eq!(refunded["balance"], 3);
        let ledger = Ledger::new(db.clone());
        let again = ledger
            .transaction({
                let (l, id) = (ledger.clone(), id.clone());
                move |tx| Box::pin(async move { l.refund_in(tx, ENTITY_SERVER, &id, None).await })
            })
            .await
            .unwrap();
        assert!(again.is_none(), "a second refund finds nothing");
        assert_eq!(ledger_matches_balance(&db, &admin).await, 3);

        // Switching the currency off skips the checks again.
        settings(&world, json!({ "currency.enabled": false })).await;
        let hidden = statement(&world, Who::Admin).await;
        assert_eq!(hidden["enabled"], false);
        assert_eq!(hidden["entries"], json!([]));
        for n in 0..4 {
            let (status, body) = create(&world, &host, &format!("Free {n}")).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        }
        assert_eq!(ledger_matches_balance(&db, &admin).await, 3);
        drop(woven);
        woven_session::stop(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_creates_cannot_overdraw() {
    with_each_backend(|db, _| async move {
        let world = Arc::new(setup(db.clone()).await);
        let (_port, handle) = serve(&world).await;
        let identity = Identity::enroll(&world, 52).await;
        let host = identity.host_id.clone();
        settings(
            &world,
            json!({
                "currency.enabled": true,
                "currency.starting_balance": 5,
                "currency.charge_own_hosts": true
            }),
        )
        .await;
        let mut tasks = Vec::new();
        for n in 0..12 {
            let (world, host) = (Arc::clone(&world), host.clone());
            tasks.push(tokio::spawn(async move {
                create(&world, &host, &format!("Race {n}")).await
            }));
        }
        let (mut accepted, mut refused) = (0, 0);
        for task in tasks {
            let (status, body) = task.await.unwrap();
            match status {
                StatusCode::ACCEPTED => accepted += 1,
                StatusCode::PAYMENT_REQUIRED => refused += 1,
                other => panic!("{other} {body}"),
            }
        }
        assert_eq!((accepted, refused), (5, 7));
        assert_eq!(ledger_matches_balance(&db, &world.admin.0.id).await, 0);
        let (_, list) = send(&world, Who::Admin, Method::GET, SERVERS, None).await;
        let servers = list["items"].as_array().map_or(0, Vec::len);
        assert!(servers >= 5, "{list}");
        woven_session::stop(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ownership_transfer_moves_the_cost() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let (_port, handle) = serve(&world).await;
        let identity = Identity::enroll(&world, 53).await;
        let host = identity.host_id.clone();
        settings(
            &world,
            json!({ "currency.enabled": true, "currency.charge_own_hosts": true }),
        )
        .await;
        send(
            &world,
            Who::Admin,
            Method::PUT,
            &format!("/api/v1/games/{GAME}/currency-cost"),
            Some(json!({ "cost": 2 })),
        )
        .await;
        let (status, created) = create(&world, &host, "Moving").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{created}");
        let id = created["server"]["id"].as_str().unwrap().to_owned();
        let admin = world.admin.0.id.clone();
        let heir = world.unrelated.0.id.clone();
        assert_eq!(ledger_matches_balance(&db, &admin).await, 1);

        // A new owner who cannot pay is refused and ownership stays.
        let adjust = format!("/api/v1/users/{heir}/currency/adjust");
        let (status, body) = send(
            &world,
            Who::Admin,
            Method::POST,
            &adjust,
            Some(json!({ "amount": -3, "note": "spent" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["balance"], 0);
        let owner_path = format!("{SERVERS}/{id}/owner");
        let (status, body) = send(
            &world,
            Who::Admin,
            Method::POST,
            &owner_path,
            Some(json!({ "user_id": heir })),
        )
        .await;
        assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{body}");
        let (_, server) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("{SERVERS}/{id}"),
            None,
        )
        .await;
        assert_eq!(server["owner_id"], admin.as_str());
        assert_eq!(owner_of(&db, &id).await, admin);
        assert_eq!(ledger_matches_balance(&db, &admin).await, 1);
        assert_eq!(ledger_matches_balance(&db, &heir).await, 0);
        assert_eq!(recorded(&world, "grant.owner_transfer"), 0);

        // Once they can, the cost moves.
        send(
            &world,
            Who::Admin,
            Method::POST,
            &adjust,
            Some(json!({ "amount": 5 })),
        )
        .await;
        let (status, body) = send(
            &world,
            Who::Admin,
            Method::POST,
            &owner_path,
            Some(json!({ "user_id": heir })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(ledger_matches_balance(&db, &admin).await, 3);
        assert_eq!(ledger_matches_balance(&db, &heir).await, 3);
        let repo = SqlCurrencyRepo::new(db.clone());
        let heir_rows = repo.list(&heir, 10, 0).await.unwrap();
        assert!(
            heir_rows
                .iter()
                .any(|r| r.kind == KIND_TRANSFER_IN && r.amount == -2)
        );
        let admin_rows = repo.list(&admin, 10, 0).await.unwrap();
        let out = admin_rows
            .iter()
            .find(|r| r.kind == KIND_TRANSFER_OUT)
            .expect("transfer out");
        assert_eq!(out.amount, 2);
        assert!(out.refund_of.is_some());

        // The charge now belongs to the new owner, so deleting refunds them.
        let ledger = Ledger::new(db.clone());
        let (l, server) = (ledger.clone(), id.clone());
        let refunded = ledger
            .transaction(move |tx| {
                Box::pin(async move { l.refund_in(tx, ENTITY_SERVER, &server, None).await })
            })
            .await
            .unwrap()
            .expect("refund");
        assert_eq!(
            (refunded.user_id.as_str(), refunded.amount),
            (heir.as_str(), 2)
        );
        woven_session::stop(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_that_does_not_happen_keeps_the_account_that_paid() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let (_port, handle) = serve(&world).await;
        let identity = Identity::enroll(&world, 54).await;
        let host = identity.host_id.clone();
        settings(
            &world,
            json!({
                "currency.enabled": true,
                "currency.charge_own_hosts": true,
                "currency.transfer_moves_cost": false,
            }),
        )
        .await;
        send(
            &world,
            Who::Admin,
            Method::PUT,
            &format!("/api/v1/games/{GAME}/currency-cost"),
            Some(json!({ "cost": 2 })),
        )
        .await;
        let (status, created) = create(&world, &host, "Payer").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{created}");
        let id = created["server"]["id"].as_str().unwrap().to_owned();
        let admin = world.admin.0.id.clone();
        let heir = world.unrelated.0.id.clone();
        let owner_path = format!("{SERVERS}/{id}/owner");

        // The owner changes but the admin keeps paying.
        let (status, body) = send(
            &world,
            Who::Admin,
            Method::POST,
            &owner_path,
            Some(json!({ "user_id": heir })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(ledger_matches_balance(&db, &admin).await, 1);

        // Ownership cannot go to a service account; the admin stays the one who paid.
        settings(&world, json!({ "currency.transfer_moves_cost": true })).await;
        let (status, body) = send(
            &world,
            Who::Admin,
            Method::POST,
            &owner_path,
            Some(json!({ "user_id": world.service.id })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(ledger_matches_balance(&db, &admin).await, 1);
        assert_eq!(ledger_matches_balance(&db, &heir).await, 0);

        // Naming the current owner is no transfer, so the cost does not move either.
        let (status, body) = send(
            &world,
            Who::Admin,
            Method::POST,
            &owner_path,
            Some(json!({ "user_id": heir })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(recorded(&world, "grant.owner_transfer"), 1);
        assert_eq!(ledger_matches_balance(&db, &admin).await, 1);
        assert_eq!(ledger_matches_balance(&db, &heir).await, 0);
        let (l, server) = (Ledger::new(db.clone()), id.clone());
        let refunded = Ledger::new(db.clone())
            .transaction(move |tx| {
                Box::pin(async move { l.refund_in(tx, ENTITY_SERVER, &server, None).await })
            })
            .await
            .unwrap()
            .expect("refund");
        assert_eq!(refunded.user_id, admin);
        woven_session::stop(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_that_fails_after_the_cost_moved_changes_nothing() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let (_port, handle) = serve(&world).await;
        let host = Identity::enroll(&world, 56).await.host_id.clone();
        charge_two(&world, &[], 0).await;
        let id = paid_server(&world, &host, "Failing").await;
        let (admin, heir) = (world.admin.0.id.clone(), world.unrelated.0.id.clone());
        let path = format!("{SERVERS}/{id}/owner");
        let transfer = || {
            send(
                &world,
                Who::Admin,
                Method::POST,
                &path,
                Some(json!({ "user_id": heir })),
            )
        };
        let grants = SqlGrantRepo::new(db.clone());
        let before = grants.for_scope("server", &id).await.unwrap();

        // The owner column is written last, after the grant and the cost.
        authz::refuse_owner_changes(&db, "game_servers").await;
        let (status, body) = transfer().await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert_eq!(owner_of(&db, &id).await, admin);
        assert_eq!(grants.for_scope("server", &id).await.unwrap(), before);
        assert_eq!(ledger_matches_balance(&db, &admin).await, 1);
        let repo = SqlCurrencyRepo::new(db.clone());
        assert_eq!(repo.count(&heir).await.unwrap(), 0);
        assert_eq!(repo.balance(&heir).await.unwrap(), None);
        assert_eq!(recorded(&world, "grant.owner_transfer"), 0);
        assert_eq!(recorded(&world, "currency.transfer"), 0);

        authz::allow_owner_changes(&db, "game_servers").await;
        let (status, body) = transfer().await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(owner_of(&db, &id).await, heir);
        assert_eq!(ledger_matches_balance(&db, &admin).await, 3);
        assert_eq!(ledger_matches_balance(&db, &heir).await, 1);
        woven_session::stop(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_corrects_an_owner_column_that_lags_behind_the_grant() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let (_port, handle) = serve(&world).await;
        let host = Identity::enroll(&world, 57).await.host_id.clone();
        charge_two(&world, &[], 0).await;
        let id = paid_server(&world, &host, "Lagging").await;
        let (admin, heir) = (world.admin.0.id.clone(), world.unrelated.0.id.clone());
        let servers = SqlGameServerRepo::new(db.clone());
        // The grant says admin, who paid; the column says somebody else.
        let (write, server, other) = (servers.clone(), id.clone(), heir.clone());
        db.tx(move |tx| {
            Box::pin(async move { write.set_owner_in(tx, &server, &other, "2026-01-01").await })
        })
        .await
        .unwrap();
        let (paid, unpaid) = (
            ledger_matches_balance(&db, &admin).await,
            SqlCurrencyRepo::new(db.clone()).count(&heir).await.unwrap(),
        );
        let path = format!("{SERVERS}/{id}/owner");
        for _ in 0..2 {
            let body = Some(json!({ "user_id": admin }));
            let (status, body) = send(&world, Who::Admin, Method::POST, &path, body).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
            let row = servers.get(&id).await.unwrap();
            assert_eq!(row.owner_id.as_deref(), Some(admin.as_str()));
            assert_eq!(owner_of(&db, &id).await, admin);
            // The second request finds nothing left to do.
            assert_eq!(recorded(&world, "grant.owner_transfer"), 1);
        }
        assert_eq!(ledger_matches_balance(&db, &admin).await, paid);
        let repo = SqlCurrencyRepo::new(db.clone());
        assert_eq!(repo.count(&heir).await.unwrap(), unpaid);
        assert_eq!(recorded(&world, "currency.transfer"), 0);
        woven_session::stop(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn of_two_transfers_at_once_one_wins_and_pays() {
    with_each_backend(|db, _| async move {
        const SERVERS: i64 = 4;
        let world = setup(db.clone()).await;
        let (_port, handle) = serve(&world).await;
        let host = Identity::enroll(&world, 57).await.host_id.clone();
        let (admin, left, right) = (
            world.admin.0.id.clone(),
            world.unrelated.0.id.clone(),
            world.other_owner.0.id.clone(),
        );
        charge_two(&world, &[&admin, &left, &right], 20).await;
        let authz = admin_authz(&world).await;
        for n in 0..SERVERS {
            let id = paid_server(&world, &host, &format!("Raced {n}")).await;
            let to_left = checked(&world, &authz, &id, &left).await;
            let to_right = checked(&world, &authz, &id, &right).await;
            // The second one waits for the first and sees its owner, so the unique owner index is
            // never what refuses it.
            let late = |why: &str| why.contains("owner was changed");
            let outcome = tokio::join!(to_left.commit(), to_right.commit());
            let winner = match outcome {
                (Ok(true), Err(ApiError::Conflict(why))) if late(&why) => &left,
                (Err(ApiError::Conflict(why)), Ok(true)) if late(&why) => &right,
                other => panic!("one transfer wins and the other conflicts: {other:?}"),
            };
            assert_eq!(&owner_of(&db, &id).await, winner);
        }
        // Every cost went back to the admin once and was paid by one of the two.
        assert_eq!(ledger_matches_balance(&db, &admin).await, 23);
        let paid = 2 * 23
            - ledger_matches_balance(&db, &left).await
            - ledger_matches_balance(&db, &right).await;
        assert_eq!(paid, 2 * SERVERS);
        let moved = usize::try_from(SERVERS).unwrap();
        assert_eq!(recorded(&world, "grant.owner_transfer"), moved);
        assert_eq!(recorded(&world, "currency.transfer"), moved);
        woven_session::stop(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn servers_swapped_at_once_both_move_their_cost() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let (_port, handle) = serve(&world).await;
        let host = Identity::enroll(&world, 58).await.host_id.clone();
        let (admin, left, right) = (
            world.admin.0.id.clone(),
            world.unrelated.0.id.clone(),
            world.other_owner.0.id.clone(),
        );
        charge_two(&world, &[&admin, &left, &right], 20).await;
        let authz = admin_authz(&world).await;
        let first = paid_server(&world, &host, "First").await;
        let second = paid_server(&world, &host, "Second").await;
        for (server, to) in [(&first, &left), (&second, &right)] {
            let moved = checked(&world, &authz, server, to).await.commit().await;
            assert!(moved.unwrap());
        }
        // Each pair pays into the balance the other one takes from.
        let (mut a, mut b) = (&left, &right);
        for _ in 0..10 {
            let there = checked(&world, &authz, &first, b).await;
            let back = checked(&world, &authz, &second, a).await;
            let (there, back) = tokio::join!(there.commit(), back.commit());
            assert!(there.unwrap() && back.unwrap());
            assert_eq!(&owner_of(&db, &first).await, b);
            assert_eq!(&owner_of(&db, &second).await, a);
            std::mem::swap(&mut a, &mut b);
        }
        assert_eq!(ledger_matches_balance(&db, &left).await, 21);
        assert_eq!(ledger_matches_balance(&db, &right).await, 21);
        assert_eq!(ledger_matches_balance(&db, &admin).await, 23);
        woven_session::stop(&world, handle).await;
    })
    .await;
}

#[test]
fn a_consumed_charge_is_a_conflict_not_a_missing_user() {
    let error = gw_server::currency::policy::api_error(LedgerError::ChargeMoved, "tokens");
    assert!(
        matches!(&error, gw_server::error::ApiError::Conflict(_)),
        "{error:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn adjusts_and_costs_are_validated() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let user = world.owner.0.id.clone();
        let adjust = format!("/api/v1/users/{user}/currency/adjust");
        let (status, body) = send(
            &world,
            Who::Admin,
            Method::POST,
            &adjust,
            Some(json!({ "amount": 1 })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "currency_disabled");
        settings(&world, json!({ "currency.enabled": true })).await;
        for amount in [
            json!(0),
            json!(1_000_001),
            json!(-1_000_001),
            json!(i64::MAX),
            json!(i64::MIN),
        ] {
            let (status, body) = send(
                &world,
                Who::Admin,
                Method::POST,
                &adjust,
                Some(json!({ "amount": amount })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{amount}: {body}");
            assert_eq!(body["code"], "validation");
        }
        let (status, _) = send(
            &world,
            Who::Admin,
            Method::POST,
            &adjust,
            Some(json!({ "amount": 1, "extra": 1 })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, body) = send(
            &world,
            Who::Admin,
            Method::POST,
            &adjust,
            Some(json!({ "amount": 1_000_000, "note": "gift" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["balance"], 1_000_003);
        let (status, body) = send(
            &world,
            Who::Admin,
            Method::POST,
            &adjust,
            Some(json!({ "amount": -1_000_000 })),
        )
        .await;
        assert_eq!(
            (status, body["balance"].as_i64()),
            (StatusCode::OK, Some(3))
        );
        let (status, _) = send(
            &world,
            Who::Admin,
            Method::POST,
            &adjust,
            Some(json!({ "amount": -4 })),
        )
        .await;
        assert_eq!(status, StatusCode::PAYMENT_REQUIRED);
        ledger_matches_balance(&db, &user).await;
        let (_, rows) = send(&world, Who::Owner, Method::GET, "/api/v1/me/currency", None).await;
        assert!(kinds(&rows).contains(&KIND_ADMIN_ADJUST.to_owned()));
        for bad in ["0", "-1", "1000001"] {
            let (status, _) = send(
                &world,
                Who::Admin,
                Method::PUT,
                &format!("/api/v1/games/{GAME}/currency-cost"),
                Some(json!({ "cost": bad.parse::<i64>().unwrap() })),
            )
            .await;
            if bad == "0" {
                assert_eq!(status, StatusCode::OK);
            } else {
                assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
            }
        }
        let (status, _) = send(
            &world,
            Who::Admin,
            Method::PUT,
            &format!("/api/v1/games/{GAME}/currency-cost"),
            Some(json!({ "cost": 1_000_000 })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = send(
            &world,
            Who::Admin,
            Method::GET,
            "/api/v1/me/currency?limit=0",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        world.app.state.shutdown.cancel();
    })
    .await;
}

fn amount_one(_: &authz::Ctx) -> Value {
    json!({ "amount": 1 })
}

fn cost_one(_: &authz::Ctx) -> Value {
    json!({ "cost": 1 })
}

#[tokio::test(flavor = "multi_thread")]
async fn routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        settings(&world, json!({ "currency.enabled": true })).await;
        let adjust = "/api/v1/users/{user}/currency/adjust";
        let cost = concat!(
            "/api/v1/games/",
            "00000000-0000-7000-8000-0000000000c1",
            "/currency-cost"
        );
        let missing = "/api/v1/games/00000000-0000-7000-8000-0000000000ff/currency-cost";
        let cases = vec![
            case(
                Method::GET,
                "/api/v1/me/currency",
                Who::Anonymous,
                Own,
                StatusCode::UNAUTHORIZED,
            ),
            case(
                Method::GET,
                "/api/v1/me/currency",
                Who::Owner,
                Own,
                StatusCode::OK,
            ),
            case(
                Method::GET,
                "/api/v1/me/currency",
                Who::Unrelated,
                Own,
                StatusCode::OK,
            ),
            case(
                Method::POST,
                adjust,
                Who::Anonymous,
                Other,
                StatusCode::UNAUTHORIZED,
            )
            .with_body(amount_one),
            case(
                Method::POST,
                adjust,
                Who::Owner,
                Other,
                StatusCode::FORBIDDEN,
            )
            .with_body(amount_one),
            case(
                Method::POST,
                adjust,
                Who::Unrelated,
                Own,
                StatusCode::FORBIDDEN,
            )
            .with_body(amount_one),
            case(
                Method::POST,
                adjust,
                Who::ServiceAccount,
                Other,
                StatusCode::FORBIDDEN,
            )
            .with_body(amount_one),
            case(Method::POST, adjust, Who::Admin, Other, StatusCode::OK).with_body(amount_one),
            case(
                Method::POST,
                adjust,
                Who::Admin,
                Unknown,
                StatusCode::NOT_FOUND,
            )
            .with_body(amount_one),
            case(
                Method::GET,
                cost,
                Who::Anonymous,
                Own,
                StatusCode::UNAUTHORIZED,
            ),
            case(Method::GET, cost, Who::Owner, Own, StatusCode::OK),
            case(Method::GET, cost, Who::Unrelated, Own, StatusCode::OK),
            case(
                Method::GET,
                missing,
                Who::Admin,
                Unknown,
                StatusCode::NOT_FOUND,
            ),
            case(
                Method::PUT,
                cost,
                Who::Anonymous,
                Own,
                StatusCode::UNAUTHORIZED,
            )
            .with_body(cost_one),
            case(Method::PUT, cost, Who::Owner, Own, StatusCode::FORBIDDEN).with_body(cost_one),
            case(
                Method::PUT,
                cost,
                Who::Unrelated,
                Own,
                StatusCode::FORBIDDEN,
            )
            .with_body(cost_one),
            case(Method::PUT, cost, Who::Admin, Own, StatusCode::OK).with_body(cost_one),
            case(
                Method::PUT,
                missing,
                Who::Admin,
                Unknown,
                StatusCode::NOT_FOUND,
            )
            .with_body(cost_one),
        ];
        authz_cases(&world, &cases).await;
        world.app.state.shutdown.cancel();
    })
    .await;
}
