//! TOTP second factors end to end: enforcement at sign-in, replay protection, recovery
//! codes, required enrollment per role (applied live), step-up, identity-provider
//! assertions, resets, the WebSocket close and the authorization rows of every route.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;
#[path = "support/ws.rs"]
mod ws_support;

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use auth_support::{Call, Reply, TestApp};
use authz::{Relation, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use futures_util::future::join_all;
use gw_db::Db;
use gw_db::repo::roles::{OPERATOR_ROLE_ID, RoleRepo, SqlRoleRepo, USER_ROLE_ID};
use gw_db::repo::secrets::SqlSecretRepo;
use gw_db::repo::users::UserRow;
use gw_protocol::browser::close_code;
use gw_server::audit::AuditOutcome;
use gw_server::auth::mfa::{IdpMfaPolicy, SignIn};
use gw_server::auth::session::{ClientInfo, Sessions};
use gw_server::auth::throttle::Limit;
use gw_server::auth::{now, timestamp};
use gw_server::cli_admin::AdminCli;
use gw_server::client_ip::ClientIp;
use gw_server::crypto::{self, KekLocator, SecretBinding, SecretStore};
use gw_server::rbac::catalog::Verb;
use gw_server::settings::{Settings, SettingsRegistry};
use harness::with_each_backend;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use totp_rs::{Algorithm, Builder, Secret};

const SESSION: &str = "/api/v1/session";
const CATALOG: &str = "/api/v1/permissions/catalog";
const ROLES: &str = "/api/v1/roles";
const SETTINGS: &str = "/api/v1/settings";
const MFA_STATUS: &str = "/api/v1/me/mfa";
const BEGIN: &str = "/api/v1/me/mfa/totp/begin";
const CONFIRM: &str = "/api/v1/me/mfa/totp/confirm";
const VERIFY: &str = "/api/v1/auth/mfa";
const DISABLE: &str = "/api/v1/me/mfa/disable";
const RECOVERY: &str = "/api/v1/me/mfa/recovery-codes";
const RESET: &str = "/api/v1/users/{user}/mfa";

async fn store_for(db: &Db, dir: &std::path::Path) -> SecretStore {
    let repo = SqlSecretRepo::new(db.clone());
    let locator = KekLocator {
        configured: None,
        credentials_dir: None,
        docker_secret: None,
        default_path: KekLocator::default_path_in(dir),
    };
    let loaded = crypto::load_or_create_with(&locator, dir, &repo)
        .await
        .unwrap();
    SecretStore::new(repo, loaded.kek)
}

/// A seeded world with the secret store and the production settings attached.
async fn rig(db: Db) -> (World, Arc<Settings>) {
    let mut world = World::new(db.clone()).await;
    let store = store_for(&db, world.app.dir.path()).await;
    let registry = SettingsRegistry::production();
    let settings = Settings::load(
        db,
        Arc::new(store.clone()),
        Arc::clone(&world.app.state.events),
        registry.build().unwrap(),
        Vec::new(),
    )
    .await
    .unwrap();
    world.app.state = world
        .app
        .state
        .clone()
        .with_secrets(store)
        .with_settings(Arc::clone(&settings));
    (world, settings)
}

/// Requests from distinct addresses, so per-address throttles never interfere.
struct Client<'a> {
    app: &'a TestApp,
    next_ip: std::cell::Cell<u8>,
}

impl<'a> Client<'a> {
    fn new(app: &'a TestApp) -> Self {
        Self {
            app,
            next_ip: std::cell::Cell::new(1),
        }
    }

    fn ip(&self) -> u8 {
        let ip = self.next_ip.get();
        self.next_ip.set(ip.wrapping_add(1).max(1));
        ip
    }

    async fn send(&self, method: Method, path: &str, cookie: &str, body: Option<Value>) -> Reply {
        let mut call = Call::new(method, path).ip(self.ip()).cookie(cookie);
        if let Some(body) = body {
            call = call.json(body);
        }
        self.app.send(call.build()).await
    }

    async fn get(&self, path: &str, cookie: &str) -> Reply {
        self.send(Method::GET, path, cookie, None).await
    }

    async fn post(&self, path: &str, cookie: &str, body: Value) -> Reply {
        self.send(Method::POST, path, cookie, Some(body)).await
    }

    async fn login(&self, user: &(UserRow, String)) -> (Reply, String) {
        let (reply, cookie) = self.app.login(&user.0.username, &user.1, self.ip()).await;
        assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
        (reply, cookie.unwrap())
    }

    async fn begin(&self, cookie: &str, body: Value) -> Reply {
        self.post(BEGIN, cookie, body).await
    }

    /// Enroll an authenticator on the session `cookie`; returns the secret and recovery codes.
    async fn enroll(&self, cookie: &str, password: &str) -> (String, Vec<String>) {
        let begun = self.begin(cookie, json!({ "password": password })).await;
        assert_eq!(begun.status, StatusCode::OK, "{begun:?}");
        assert_eq!(begun.headers["cache-control"], "no-store");
        let secret = begun.body["secret"].as_str().unwrap().to_owned();
        assert!(
            begun.body["otpauth_uri"]
                .as_str()
                .unwrap()
                .starts_with("otpauth://totp/")
        );
        assert!(begun.body["qr_svg"].as_str().unwrap().contains("<svg"));
        let confirmed = self
            .post(CONFIRM, cookie, json!({ "code": code(&secret, 0) }))
            .await;
        assert_eq!(confirmed.status, StatusCode::OK, "{confirmed:?}");
        let codes: Vec<String> = confirmed.body["recovery_codes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c.as_str().unwrap().to_owned())
            .collect();
        (secret, codes)
    }

    /// Present `body` to `POST /auth/mfa`; returns the reply and the renewed cookie.
    async fn verify(&self, cookie: &str, body: Value) -> (Reply, Option<String>) {
        let reply = self.post(VERIFY, cookie, body).await;
        let renewed = reply.session_cookie();
        (reply, renewed)
    }
}

/// The authenticator code for `secret` at now plus `offset` seconds.
fn code(secret: &str, offset: i64) -> String {
    let totp = Builder::new()
        .with_algorithm(Algorithm::SHA1)
        .with_secret(Secret::try_from_base32(secret).unwrap())
        .build()
        .unwrap();
    let at = u64::try_from(now().unix_timestamp() + offset).unwrap();
    totp.generate(at).to_string()
}

fn code_of(reply: &Reply) -> &str {
    reply.body["code"].as_str().unwrap_or_default()
}

/// Set `mfa_verified_at` of every session of `user_id`.
async fn age_verification(db: &Db, user_id: &str, minutes: i64) {
    let at = timestamp(now() - time::Duration::minutes(minutes));
    let sql = "UPDATE sessions SET mfa_verified_at = $1 WHERE user_id = $2";
    match db {
        Db::Sqlite(p) => {
            sqlx::query(sql)
                .bind(&at)
                .bind(user_id)
                .execute(&p.writer)
                .await
                .unwrap();
        }
        Db::Postgres(p) => {
            sqlx::query(sql)
                .bind(&at)
                .bind(user_id)
                .execute(&p.pool)
                .await
                .unwrap();
        }
    }
}

type MfaColumns = (String, Option<String>, String);
type SealedBlobs = (Vec<u8>, Vec<u8>, Vec<u8>);

/// The account row references the TOTP secret by id only; the sealed row opens to it and
/// holds no plaintext copy.
async fn assert_sealed_only(app: &TestApp, user_id: &str, secret: &str) {
    let mfa = "SELECT totp_secret_id, enabled_at, created_at FROM user_mfa WHERE user_id = $1";
    let sealed = "SELECT ciphertext, wrapped_dek, nonce FROM secrets WHERE id = $1";
    let (columns, blobs): (MfaColumns, SealedBlobs) = match &app.db {
        Db::Sqlite(p) => {
            let row: MfaColumns = sqlx::query_as(mfa)
                .bind(user_id)
                .fetch_one(&p.reader)
                .await
                .unwrap();
            let blobs = sqlx::query_as(sealed)
                .bind(&row.0)
                .fetch_one(&p.reader)
                .await
                .unwrap();
            (row, blobs)
        }
        Db::Postgres(p) => {
            let row: MfaColumns = sqlx::query_as(mfa)
                .bind(user_id)
                .fetch_one(&p.pool)
                .await
                .unwrap();
            let blobs = sqlx::query_as(sealed)
                .bind(&row.0)
                .fetch_one(&p.pool)
                .await
                .unwrap();
            (row, blobs)
        }
    };
    let (secret_id, enabled_at, created_at) = columns;
    for value in [
        secret_id.as_str(),
        enabled_at.as_deref().unwrap_or(""),
        &created_at,
    ] {
        assert!(!value.contains(secret), "plaintext in user_mfa");
    }
    let parsed = Secret::try_from_base32(secret).unwrap();
    let raw = parsed.as_bytes();
    for blob in [&blobs.0, &blobs.1, &blobs.2] {
        assert!(!blob.windows(secret.len()).any(|w| w == secret.as_bytes()));
        assert!(!blob.windows(raw.len()).any(|w| w == raw));
    }
    let store = app.state.secrets.as_ref().unwrap();
    let opened = store
        .open(
            &secret_id,
            &SecretBinding::new("user_mfa", user_id, "totp_secret_id"),
        )
        .await
        .unwrap();
    assert_eq!(opened.expose_secret(), secret);
}

async fn secret_rows(db: &Db) -> i64 {
    let sql = "SELECT COUNT(*) FROM secrets";
    let (count,): (i64,) = match db {
        Db::Sqlite(p) => sqlx::query_as(sql).fetch_one(&p.reader).await.unwrap(),
        Db::Postgres(p) => sqlx::query_as(sql).fetch_one(&p.pool).await.unwrap(),
    };
    count
}

fn client_info() -> ClientInfo {
    let addr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 250));
    ClientInfo::new(
        ClientIp {
            addr,
            peer: addr,
            forwarded_header_present: false,
            proxy_misconfigured: false,
        },
        &axum::http::HeaderMap::new(),
    )
}

/// A session as an identity-provider sign-in creates it; returns the cookie value.
async fn sso_session(app: &TestApp, user: UserRow, mfa_asserted: bool) -> String {
    let issued = Sessions::new(&app.db, &app.state.auth)
        .create_with(
            &user,
            &client_info(),
            SignIn::IdentityProvider { mfa_asserted },
        )
        .await
        .unwrap();
    issued.token.to_hex().to_string()
}

/// A custom role that requires MFA, granting `server.view`; returns its id.
async fn mfa_role(client: &Client<'_>, admin_cookie: &str, name: &str) -> String {
    let reply = client
        .post(
            ROLES,
            admin_cookie,
            json!({ "name": name, "verbs": ["server.view"], "require_mfa": false }),
        )
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{reply:?}");
    reply.body["id"].as_str().unwrap().to_owned()
}

async fn require_mfa(client: &Client<'_>, admin_cookie: &str, role: &str, on: bool) {
    let reply = client
        .send(
            Method::PATCH,
            &format!("{ROLES}/{role}"),
            admin_cookie,
            Some(json!({ "require_mfa": on })),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
}

async fn assign(client: &Client<'_>, admin_cookie: &str, user: &str, role: &str) {
    let reply = client
        .send(
            Method::PUT,
            &format!("/api/v1/users/{user}/roles/{role}"),
            admin_cookie,
            None,
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{reply:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn starting_enrollment_needs_the_current_password_and_counts_wrong_ones() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let client = Client::new(&world.app);
        let alice = world.app.user_with_roles("alice", &[USER_ROLE_ID]).await;
        let (_, cookie) = client.login(&alice).await;

        for body in [
            json!({}),
            json!({ "password": "not-the-password" }),
            json!({ "password": "" }),
        ] {
            let reply = client.begin(&cookie, body).await;
            assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{reply:?}");
            assert_eq!(code_of(&reply), "validation");
        }
        let status = client.get(MFA_STATUS, &cookie).await;
        assert_eq!(status.body["pending"], false, "nothing was started");
        let denied = world
            .app
            .audit
            .events()
            .into_iter()
            .filter(|e| e.action == "mfa.enroll_begin" && e.outcome == AuditOutcome::Denied)
            .count();
        assert_eq!(denied, 3);

        let begun = client.begin(&cookie, json!({ "password": alice.1 })).await;
        assert_eq!(begun.status, StatusCode::OK, "{begun:?}");
        assert!(begun.body["secret"].as_str().is_some());

        // Wrong passwords use up the account's attempts like any password check, from any
        // address, until even the right password waits.
        let mut limited = None;
        for _ in 0..=Limit::PER_ACCOUNT.burst {
            let reply = client
                .begin(&cookie, json!({ "password": "not-the-password" }))
                .await;
            if reply.status == StatusCode::TOO_MANY_REQUESTS {
                limited = Some(reply);
                break;
            }
        }
        assert!(limited.is_some(), "wrong passwords are throttled");
        let reply = client.begin(&cookie, json!({ "password": alice.1 })).await;
        assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS, "{reply:?}");
        let serialised = format!("{:?}", world.app.audit.events());
        assert!(!serialised.contains(&alice.1) && !serialised.contains("not-the-password"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_password_alone_does_not_unlock_an_account_with_mfa() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let client = Client::new(&world.app);
        let alice = world.app.user_with_roles("alice", &[USER_ROLE_ID]).await;
        let (_, first) = client.login(&alice).await;
        let (_, second) = client.login(&alice).await;
        let (secret, recovery) = client.enroll(&first, &alice.1).await;
        assert_eq!(recovery.len(), 10);
        // Enrolling ends the account's other sessions and keeps this one.
        assert_eq!(
            client.get(SESSION, &second).await.status,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(client.get(SESSION, &first).await.status, StatusCode::OK);
        // The secret is stored only as a sealed secret, never in the account row.
        assert_sealed_only(&world.app, &alice.0.id, &secret).await;
        let status = client.get(MFA_STATUS, &first).await;
        assert_eq!(status.body["enabled"], true);
        assert_eq!(status.body["recovery_codes_left"], 10);

        // A password sign-in now waits for the code: every API but the code route refuses.
        let (signed, pending) = client.login(&alice).await;
        assert_eq!(signed.body["mfa_required"], true);
        for path in [
            SESSION,
            CATALOG,
            MFA_STATUS,
            "/api/v1/notifications",
            "/api/openapi.json",
        ] {
            let reply = client.get(path, &pending).await;
            assert_eq!(reply.status, StatusCode::FORBIDDEN, "{path}: {reply:?}");
            assert_eq!(code_of(&reply), "mfa_required", "{path}");
        }
        let reply = client.post(BEGIN, &pending, json!({})).await;
        assert_eq!(code_of(&reply), "mfa_required");
        let reply = client
            .send(Method::DELETE, "/api/v1/sessions", &pending, None)
            .await;
        assert_eq!(code_of(&reply), "mfa_required");

        // A wrong code is refused; a valid one unlocks and renews the session id.
        let (wrong, _) = client.verify(&pending, json!({ "code": "000000" })).await;
        let (wrong_again, _) = client.verify(&pending, json!({ "code": "12345" })).await;
        for reply in [&wrong, &wrong_again] {
            assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{reply:?}");
            assert_eq!(code_of(reply), "mfa_invalid_code");
        }
        let valid = code(&secret, 30);
        let (unlocked, renewed) = client.verify(&pending, json!({ "code": valid })).await;
        assert_eq!(unlocked.status, StatusCode::OK, "{unlocked:?}");
        assert_eq!(unlocked.body["mfa_required"], false);
        let renewed = renewed.unwrap();
        assert_eq!(
            client.get(SESSION, &pending).await.status,
            StatusCode::UNAUTHORIZED
        );
        let info = client.get(SESSION, &renewed).await;
        assert_eq!(info.status, StatusCode::OK);
        assert_eq!(info.body["session"]["mfa_satisfied"], true);
        assert!(info.body["session"]["mfa_verified_at"].is_string());
        assert_eq!(client.get(CATALOG, &renewed).await.status, StatusCode::OK);

        // The same code is refused on another sign-in.
        let (_, replay_session) = client.login(&alice).await;
        let (replayed, _) = client
            .verify(&replay_session, json!({ "code": valid }))
            .await;
        assert_eq!(replayed.status, StatusCode::BAD_REQUEST, "{replayed:?}");
        assert_eq!(code_of(&replayed), "mfa_invalid_code");

        // A recovery code works once, in any case and with spaces.
        let spaced = recovery[0].to_ascii_uppercase().replace('-', " ");
        let (recovered, renewed) = client
            .verify(&replay_session, json!({ "recovery_code": spaced }))
            .await;
        assert_eq!(recovered.status, StatusCode::OK, "{recovered:?}");
        assert_eq!(
            client.get(CATALOG, &renewed.unwrap()).await.status,
            StatusCode::OK
        );
        let (_, another) = client.login(&alice).await;
        let (reused, _) = client
            .verify(&another, json!({ "recovery_code": recovery[0] }))
            .await;
        assert_eq!(code_of(&reused), "mfa_invalid_code");
        let status = client
            .get(
                MFA_STATUS,
                &client
                    .verify(&another, json!({ "recovery_code": recovery[1] }))
                    .await
                    .1
                    .unwrap(),
            )
            .await;
        assert_eq!(status.body["recovery_codes_left"], 8);

        // Both fields, or neither, are refused before any check.
        let (_, another) = client.login(&alice).await;
        let (both, _) = client
            .verify(
                &another,
                json!({ "code": "123456", "recovery_code": recovery[2] }),
            )
            .await;
        assert_eq!(both.status, StatusCode::BAD_REQUEST);
        assert_eq!(code_of(&both), "validation");

        let actions = world.app.audit.actions();
        for action in ["mfa.enable", "mfa.verify", "mfa.recovery_code_used"] {
            assert!(actions.contains(&action), "{action}: {actions:?}");
        }
        // Sign-out works while the code is outstanding.
        let (_, pending) = client.login(&alice).await;
        let out = client
            .post("/api/v1/auth/logout", &pending, json!({}))
            .await;
        assert_eq!(out.status, StatusCode::NO_CONTENT);
        assert_eq!(
            client.get(SESSION, &pending).await.status,
            StatusCode::UNAUTHORIZED
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mfa_attempts_are_throttled_per_account() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let client = Client::new(&world.app);
        let bob = world.app.user_with_roles("bob", &[USER_ROLE_ID]).await;
        let (_, cookie) = client.login(&bob).await;
        let (secret, _) = client.enroll(&cookie, &bob.1).await;
        let (_, pending) = client.login(&bob).await;
        let mut limited = false;
        for _ in 0..12 {
            let (reply, _) = client.verify(&pending, json!({ "code": "999999" })).await;
            if reply.status == StatusCode::TOO_MANY_REQUESTS {
                limited = true;
                assert!(reply.headers.contains_key("retry-after"));
                break;
            }
            assert_eq!(code_of(&reply), "mfa_invalid_code");
        }
        assert!(limited, "failures must back off");
        // Even the right code waits out the backoff.
        let (reply, _) = client
            .verify(&pending, json!({ "code": code(&secret, 30) }))
            .await;
        assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_wrong_codes_from_many_addresses_stop_at_the_account_limit() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let client = Client::new(&world.app);
        let bob = world.app.user_with_roles("bob", &[USER_ROLE_ID]).await;
        let (_, cookie) = client.login(&bob).await;
        let (secret, _) = client.enroll(&cookie, &bob.1).await;
        let (_, pending) = client.login(&bob).await;
        let burst = Limit::PER_ACCOUNT.burst as usize;
        // Every guess comes from its own address, so only the account and session limits
        // apply, and all of them are in flight before any code check finishes.
        let replies = join_all((0..burst * 4).map(|n| {
            let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, u8::try_from(n + 1).unwrap()));
            world.app.send(
                Call::post(VERIFY)
                    .ip_addr(ip)
                    .cookie(&pending)
                    .json(json!({ "code": "999999" }))
                    .build(),
            )
        }))
        .await;
        let checked = replies
            .iter()
            .filter(|r| code_of(r) == "mfa_invalid_code")
            .count();
        let limited = replies
            .iter()
            .filter(|r| r.status == StatusCode::TOO_MANY_REQUESTS)
            .count();
        assert_eq!(
            checked, burst,
            "only the account limit may reach the code check"
        );
        assert_eq!(limited, replies.len() - burst);
        let denied = world
            .app
            .audit
            .events()
            .into_iter()
            .filter(|e| e.action == "mfa.verify" && e.outcome == AuditOutcome::Denied)
            .count();
        assert_eq!(denied, burst);
        // The right code waits out the backoff too.
        let (reply, _) = client
            .verify(&pending, json!({ "code": code(&secret, 0) }))
            .await;
        assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_role_that_requires_mfa_forces_enrollment_without_signing_anyone_out() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let client = Client::new(&world.app);
        let admin = world.session_for(Who::Admin).await.unwrap();

        // No role requires MFA out of the box, and the Admin is not asked to enroll.
        let roles = client.get(ROLES, &admin).await;
        assert_eq!(roles.status, StatusCode::OK);
        for role in roles.body.as_array().unwrap() {
            assert_eq!(role["require_mfa"], false, "{role}");
        }
        let info = client.get(SESSION, &admin).await;
        assert_eq!(info.body["session"]["mfa_enrollment_required"], false);

        let role = mfa_role(&client, &admin, "Needs MFA").await;
        let carol = world.app.user_with_roles("carol", &[USER_ROLE_ID]).await;
        assign(&client, &admin, &carol.0.id, &role).await;
        let (_, cookie) = client.login(&carol).await;
        assert_eq!(client.get(CATALOG, &cookie).await.status, StatusCode::OK);

        // Turning the flag on applies to carol's next request; she stays signed in.
        require_mfa(&client, &admin, &role, true).await;
        let blocked = client.get(CATALOG, &cookie).await;
        assert_eq!(blocked.status, StatusCode::FORBIDDEN, "{blocked:?}");
        assert_eq!(code_of(&blocked), "mfa_enrollment_required");
        let reply = client
            .post(DISABLE, &cookie, json!({ "code": "123456" }))
            .await;
        assert_eq!(code_of(&reply), "mfa_enrollment_required");
        let info = client.get(SESSION, &cookie).await;
        assert_eq!(info.status, StatusCode::OK, "session info stays reachable");
        assert_eq!(info.body["session"]["mfa_enrollment_required"], true);
        assert_eq!(info.body["session"]["mfa_satisfied"], false);
        assert_eq!(client.get(MFA_STATUS, &cookie).await.status, StatusCode::OK);

        // A new sign-in says so up front.
        let (signed, _) = client.login(&carol).await;
        assert_eq!(signed.body["mfa_enrollment_required"], true);

        // Enrolling on the same session unlocks it.
        let (secret, _) = client.enroll(&cookie, &carol.1).await;
        assert_eq!(client.get(CATALOG, &cookie).await.status, StatusCode::OK);
        // While the role requires MFA it cannot be turned off.
        let refused = client
            .post(DISABLE, &cookie, json!({ "code": code(&secret, 30) }))
            .await;
        assert_eq!(refused.status, StatusCode::CONFLICT);
        assert_eq!(code_of(&refused), "mfa_required_by_role");

        // Turning the flag off lets carol disable it with a code; other sessions end.
        require_mfa(&client, &admin, &role, false).await;
        let off = client
            .post(DISABLE, &cookie, json!({ "code": code(&secret, 30) }))
            .await;
        assert_eq!(off.status, StatusCode::NO_CONTENT, "{off:?}");
        let status = client.get(MFA_STATUS, &cookie).await;
        assert_eq!(status.body["enabled"], false);
        let (signed, _) = client.login(&carol).await;
        assert_eq!(signed.body["mfa_required"], false);
        assert!(world.app.audit.actions().contains(&"mfa.disable"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_run_admin_is_not_forced_to_enroll() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db.clone());
        app.state.auth.start(&app.db).await.unwrap();
        let token = std::fs::read_to_string(app.dir.path().join("setup-token")).unwrap();
        let password = auth_support::password();
        let reply = app
            .send(
                Call::post("/api/v1/setup")
                    .json(json!({
                        "token": token.trim(),
                        "username": "first",
                        "email": "first@example.com",
                        "password": password,
                    }))
                    .build(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{reply:?}");
        assert_eq!(reply.body["mfa_required"], false);
        assert_eq!(reply.body["mfa_enrollment_required"], false);
        let cookie = reply.session_cookie().unwrap();
        let roles = app.send(Call::get(ROLES).cookie(&cookie).build()).await;
        assert_eq!(roles.status, StatusCode::OK);
        let held = SqlRoleRepo::new(db.clone()).list().await.unwrap();
        assert!(held.iter().all(|role| !role.require_mfa));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn step_up_asks_only_accounts_with_mfa_for_a_recent_code() {
    with_each_backend(|db, _| async move {
        let (mut world, settings) = rig(db.clone()).await;
        let strong = world
            .add_user("strong", &[gw_db::repo::roles::ADMIN_ROLE_ID], &[])
            .await;
        world
            .add_user("setmgr", &[USER_ROLE_ID], &[Verb::SettingsManage])
            .await;
        let client = Client::new(&world.app);
        let plain_admin = world.session_for(Who::Admin).await.unwrap();
        let (_, cookie) = client.login(&strong).await;
        let (secret, _) = client.enroll(&cookie, &strong.1).await;
        let new_role = |name: &str| json!({ "name": name, "verbs": [] });

        // Enrollment counts as a fresh verification.
        assert_eq!(
            client.post(ROLES, &cookie, new_role("a")).await.status,
            StatusCode::CREATED
        );
        // Nine minutes is still fresh; eleven is not.
        age_verification(&db, &strong.0.id, 9).await;
        assert_eq!(
            client.post(ROLES, &cookie, new_role("b")).await.status,
            StatusCode::CREATED
        );
        age_verification(&db, &strong.0.id, 11).await;
        let stale = client.post(ROLES, &cookie, new_role("c")).await;
        assert_eq!(stale.status, StatusCode::FORBIDDEN, "{stale:?}");
        assert_eq!(code_of(&stale), "mfa_stepup_required");
        for (method, path) in [
            (
                Method::DELETE,
                RESET.replace("{user}", &world.unrelated.0.id),
            ),
            (
                Method::POST,
                format!("/api/v1/users/{}/password-reset", world.unrelated.0.id),
            ),
            (
                Method::PUT,
                format!(
                    "/api/v1/users/{}/roles/{OPERATOR_ROLE_ID}",
                    world.unrelated.0.id
                ),
            ),
        ] {
            let reply = client.send(method, &path, &cookie, None).await;
            assert_eq!(code_of(&reply), "mfa_stepup_required", "{path}");
        }
        let grant = client
            .post(
                "/api/v1/grants",
                &cookie,
                json!({
                    "principal_type": "user",
                    "principal_id": world.unrelated.0.id,
                    "permission": "server.view",
                    "scope_type": "global"
                }),
            )
            .await;
        assert_eq!(code_of(&grant), "mfa_stepup_required");
        // updates.* settings and the step-up toggles themselves ask too.
        let reply = client
            .send(
                Method::PATCH,
                SETTINGS,
                &cookie,
                Some(json!({ "updates.check_enabled": true })),
            )
            .await;
        assert_eq!(code_of(&reply), "mfa_stepup_required");
        for (path, body) in [
            ("/api/v1/updates/apply", json!({ "version": "9.9.9" })),
            ("/api/v1/updates/rollback", json!({})),
        ] {
            let reply = client.send(Method::POST, path, &cookie, Some(body)).await;
            assert_eq!(code_of(&reply), "mfa_stepup_required", "{path}");
        }
        let reply = client
            .send(
                Method::PATCH,
                SETTINGS,
                &cookie,
                Some(json!({ "auth.stepup.hosts": false })),
            )
            .await;
        assert_eq!(code_of(&reply), "mfa_stepup_required");
        assert!(world.app.audit.actions().contains(&"mfa.stepup"));

        // A code makes the session fresh again.
        let (verified, renewed) = client
            .verify(&cookie, json!({ "code": code(&secret, 30) }))
            .await;
        assert_eq!(verified.status, StatusCode::OK, "{verified:?}");
        let cookie = renewed.unwrap();
        assert_eq!(
            client.post(ROLES, &cookie, new_role("c")).await.status,
            StatusCode::CREATED
        );

        // An Admin without MFA is never prompted, also for the toggles.
        assert_eq!(
            client.post(ROLES, &plain_admin, new_role("d")).await.status,
            StatusCode::CREATED
        );
        let reply = client
            .send(
                Method::PATCH,
                SETTINGS,
                &plain_admin,
                Some(json!({ "auth.stepup.users_roles": false, "auth.stepup.updates": false })),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
        assert!(!settings.get::<bool>("auth.stepup.users_roles").unwrap());

        // With the toggle off nobody is prompted for that group; the toggles still are.
        age_verification(&db, &strong.0.id, 30).await;
        assert_eq!(
            client.post(ROLES, &cookie, new_role("e")).await.status,
            StatusCode::CREATED
        );
        let reply = client
            .send(
                Method::PATCH,
                SETTINGS,
                &cookie,
                Some(json!({ "updates.check_enabled": true })),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
        // Past the step-up; this world runs no update service.
        let reply = client
            .send(
                Method::POST,
                "/api/v1/updates/rollback",
                &cookie,
                Some(json!({})),
            )
            .await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{reply:?}");
        let reply = client
            .send(
                Method::PATCH,
                SETTINGS,
                &cookie,
                Some(json!({ "auth.stepup.users_roles": true })),
            )
            .await;
        assert_eq!(code_of(&reply), "mfa_stepup_required");
        // Non-admins still cannot change the toggles at all.
        let manager = world.session_for(Who::Named("setmgr")).await.unwrap();
        let reply = client
            .send(
                Method::PATCH,
                SETTINGS,
                &manager,
                Some(json!({ "auth.stepup.users_roles": true })),
            )
            .await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert_eq!(code_of(&reply), "forbidden");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn identity_provider_sign_ins_satisfy_mfa_only_when_trusted_and_matching() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let client = Client::new(&world.app);
        let admin = world.session_for(Who::Admin).await.unwrap();
        let role = mfa_role(&client, &admin, "SSO MFA").await;
        require_mfa(&client, &admin, &role, true).await;
        let enrolled = world.app.user_with_roles("enrolled", &[USER_ROLE_ID]).await;
        let fresh = world.app.user_with_roles("fresh", &[USER_ROLE_ID]).await;
        let (_, cookie) = client.login(&enrolled).await;
        let (secret, _) = client.enroll(&cookie, &enrolled.1).await;
        for user in [&enrolled, &fresh] {
            assign(&client, &admin, &user.0.id, &role).await;
        }

        let amr = vec!["pwd".to_owned(), "mfa".to_owned()];
        let wanted = vec!["mfa".to_owned()];
        let untrusted = IdpMfaPolicy {
            satisfies_mfa: false,
            required_amr: &wanted,
            required_acr: None,
        };
        let trusted = IdpMfaPolicy {
            satisfies_mfa: true,
            required_amr: &wanted,
            required_acr: None,
        };
        let sso = |user: &UserRow, asserted: bool| sso_session(&world.app, user.clone(), asserted);

        // Untrusted provider: the enrolled user still enters a local code, the other enrolls.
        let pending = sso(&enrolled.0, untrusted.accepts(&amr, None)).await;
        assert_eq!(
            code_of(&client.get(SESSION, &pending).await),
            "mfa_required"
        );
        let (ok, _) = client
            .verify(&pending, json!({ "code": code(&secret, 30) }))
            .await;
        assert_eq!(ok.status, StatusCode::OK, "{ok:?}");
        let pending = sso(&fresh.0, untrusted.accepts(&amr, None)).await;
        assert_eq!(
            code_of(&client.get(CATALOG, &pending).await),
            "mfa_enrollment_required"
        );
        // A trusted provider whose token lacks the required method is not enough either.
        let pending = sso(&fresh.0, trusted.accepts(&["pwd".to_owned()], None)).await;
        assert_eq!(
            code_of(&client.get(CATALOG, &pending).await),
            "mfa_enrollment_required"
        );

        // Trusted with a matching amr: satisfied, and fresh for step-up.
        for user in [&enrolled, &fresh] {
            let cookie = sso(&user.0, trusted.accepts(&amr, None)).await;
            let info = client.get(SESSION, &cookie).await;
            assert_eq!(info.status, StatusCode::OK, "{info:?}");
            assert_eq!(info.body["session"]["mfa_satisfied"], true);
            assert_eq!(client.get(CATALOG, &cookie).await.status, StatusCode::OK);
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn admin_and_cli_resets_remove_the_second_factors() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let client = Client::new(&world.app);
        let admin = world.session_for(Who::Admin).await.unwrap();
        let dave = world.app.user_with_roles("dave", &[USER_ROLE_ID]).await;
        let (_, cookie) = client.login(&dave).await;
        client.enroll(&cookie, &dave.1).await;
        let secrets_before = secret_rows(&db).await;

        let path = RESET.replace("{user}", &dave.0.id);
        let reply = client.send(Method::DELETE, &path, &admin, None).await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{reply:?}");
        assert_eq!(
            client.get(SESSION, &cookie).await.status,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(secret_rows(&db).await, secrets_before - 1);
        let (signed, cookie) = client.login(&dave).await;
        assert_eq!(signed.body["mfa_required"], false);
        assert_eq!(client.get(MFA_STATUS, &cookie).await.body["enabled"], false);
        let reset = world
            .app
            .audit
            .events()
            .into_iter()
            .find(|e| e.action == "mfa.reset")
            .expect("audited");
        assert!(reset.is_security());

        // The recovery CLI clears them too, without the KEK.
        client.enroll(&cookie, &dave.1).await;
        let cli = AdminCli::new(
            &auth_support::test_config(world.app.dir.path()),
            db.clone(),
            world.app.audit.clone(),
        );
        let text = cli.reset_mfa("dave").await.unwrap();
        assert!(text.contains("removed"), "{text}");
        assert_eq!(
            client.get(SESSION, &cookie).await.status,
            StatusCode::UNAUTHORIZED
        );
        let (signed, _) = client.login(&dave).await;
        assert_eq!(signed.body["mfa_required"], false);
        assert_eq!(secret_rows(&db).await, secrets_before - 1);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_socket_closes_when_mfa_becomes_required_and_the_session_survives() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let client = Client::new(&world.app);
        let admin = world.session_for(Who::Admin).await.unwrap();
        let role = mfa_role(&client, &admin, "Socket MFA").await;
        let erin = world.app.user_with_roles("erin", &[USER_ROLE_ID]).await;
        assign(&client, &admin, &erin.0.id, &role).await;
        let (_, cookie) = client.login(&erin).await;

        let live = ws_support::Live::start(world.app.state.clone()).await;
        let mut socket = live.connect(&cookie).await;
        require_mfa(&client, &admin, &role, true).await;
        assert_eq!(
            socket.expect_close(ws_support::PATIENCE).await,
            Some(close_code::MFA_REQUIRED)
        );
        // Still signed in; the socket is refused until the account enrolls.
        assert_eq!(client.get(SESSION, &cookie).await.status, StatusCode::OK);
        let refused =
            ws_support::Client::connect(live.addr, Some(&cookie), Some(&live.origin())).await;
        assert_eq!(refused.err(), Some(403));
        live.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mfa_routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let (mut world, _) = rig(db).await;
        world
            .add_user("usermgr", &[USER_ROLE_ID], &[Verb::UserManage])
            .await;
        let code = |_: &authz::Ctx| json!({ "code": "000000" });
        authz_cases(
            &world,
            &[
                case(
                    Method::GET,
                    MFA_STATUS,
                    Who::Owner,
                    Relation::Own,
                    StatusCode::OK,
                ),
                case(
                    Method::GET,
                    MFA_STATUS,
                    Who::Anonymous,
                    Relation::Own,
                    StatusCode::UNAUTHORIZED,
                ),
                case(
                    Method::GET,
                    MFA_STATUS,
                    Who::Disabled,
                    Relation::Own,
                    StatusCode::UNAUTHORIZED,
                ),
                case(
                    Method::POST,
                    BEGIN,
                    Who::Owner,
                    Relation::Own,
                    StatusCode::OK,
                )
                .with_body(|ctx| json!({ "password": ctx.caller.as_ref().unwrap().1 })),
                case(
                    Method::POST,
                    BEGIN,
                    Who::Anonymous,
                    Relation::Own,
                    StatusCode::UNAUTHORIZED,
                ),
                case(
                    Method::POST,
                    CONFIRM,
                    Who::Unrelated,
                    Relation::Own,
                    StatusCode::CONFLICT,
                )
                .with_body(code),
                case(
                    Method::POST,
                    CONFIRM,
                    Who::Anonymous,
                    Relation::Own,
                    StatusCode::UNAUTHORIZED,
                )
                .with_body(code),
                case(
                    Method::POST,
                    VERIFY,
                    Who::Unrelated,
                    Relation::Own,
                    StatusCode::CONFLICT,
                )
                .with_body(code),
                case(
                    Method::POST,
                    VERIFY,
                    Who::Anonymous,
                    Relation::Own,
                    StatusCode::UNAUTHORIZED,
                )
                .with_body(code),
                case(
                    Method::POST,
                    DISABLE,
                    Who::Unrelated,
                    Relation::Own,
                    StatusCode::CONFLICT,
                )
                .with_body(code),
                case(
                    Method::POST,
                    DISABLE,
                    Who::Anonymous,
                    Relation::Own,
                    StatusCode::UNAUTHORIZED,
                )
                .with_body(code),
                case(
                    Method::POST,
                    RECOVERY,
                    Who::Unrelated,
                    Relation::Own,
                    StatusCode::CONFLICT,
                )
                .with_body(code),
                case(
                    Method::POST,
                    RECOVERY,
                    Who::Anonymous,
                    Relation::Own,
                    StatusCode::UNAUTHORIZED,
                )
                .with_body(code),
                case(
                    Method::DELETE,
                    RESET,
                    Who::Admin,
                    Relation::Other,
                    StatusCode::NO_CONTENT,
                ),
                case(
                    Method::DELETE,
                    RESET,
                    Who::Named("usermgr"),
                    Relation::Other,
                    StatusCode::NO_CONTENT,
                ),
                case(
                    Method::DELETE,
                    RESET,
                    Who::Admin,
                    Relation::Unknown,
                    StatusCode::NOT_FOUND,
                ),
                case(
                    Method::DELETE,
                    RESET,
                    Who::Unrelated,
                    Relation::Other,
                    StatusCode::FORBIDDEN,
                ),
                case(
                    Method::DELETE,
                    RESET,
                    Who::Operator,
                    Relation::Other,
                    StatusCode::FORBIDDEN,
                ),
                case(
                    Method::DELETE,
                    RESET,
                    Who::Anonymous,
                    Relation::Other,
                    StatusCode::UNAUTHORIZED,
                ),
            ],
        )
        .await;
        // The ceiling: a delegated user manager cannot reset an Admin's second factor.
        let manager = world.session_for(Who::Named("usermgr")).await.unwrap();
        let reply = world
            .app
            .send(
                Call::delete(&RESET.replace("{user}", &world.admin.0.id))
                    .cookie(&manager)
                    .build(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert_eq!(reply.body["code"], "grant_exceeds_actor");
    })
    .await;
}
