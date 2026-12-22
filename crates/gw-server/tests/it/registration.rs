//! Self-registration against an in-process SMTP server: the setting and its SMTP guard, the
//! non-revealing answer, the confirmation that lets the account sign in, throttling, the
//! clean-up of unconfirmed accounts and the authorization rows of the route.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, smtp};

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use auth_support::{Call, Reply, password};
use authz::{Case, Ctx, Relation, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::roles::{RoleRepo, SqlRoleRepo};
use gw_db::repo::secrets::SqlSecretRepo;
use gw_db::repo::users::{SqlUserRepo, UserRepo, UserRow};
use gw_server::auth::now;
use gw_server::auth::password::MAX_PASSWORD_CHARS;
use gw_server::config::ServerConfig;
use gw_server::crypto::{self, KekLocator, SecretStore};
use gw_server::email::{EmailService, OutboxOptions};
use gw_server::jobs::builtin::SessionCleanup;
use gw_server::jobs::registry::JobDeps;
use gw_server::jobs::{Job, JobContext, TokioClock};
use gw_server::settings::{Settings, SettingsRegistry};
use harness::with_each_backend;
use serde_json::{Value, json};
use smtp::{Behavior, FakeSmtp, Received};
use tokio_util::sync::CancellationToken;

const PUBLIC_URL: &str = "https://gw.test";
const REGISTRATION: &str = "auth.registration_enabled";
const LONG_AGO: &str = "2026-01-01T00:00:00.000Z";

struct Rig {
    world: World,
    email: Arc<EmailService>,
    fake: FakeSmtp,
    db: Db,
    mailer_password: String,
    /// Mail the fake server already handed out, so a test sees only new messages.
    seen: AtomicUsize,
}

/// A world with the email service attached; SMTP is configured but not yet verified and
/// registration is off.
async fn rig(db: Db) -> Rig {
    rig_with(db, |_| {}).await
}

/// [`rig`] with `adjust` applied to the test configuration.
async fn rig_with(db: Db, adjust: impl FnOnce(&mut ServerConfig)) -> Rig {
    let mut world = World::with_config(db.clone(), adjust).await;
    let dir = world.app.dir.path().to_path_buf();
    let repo = SqlSecretRepo::new(db.clone());
    let locator = KekLocator {
        configured: None,
        credentials_dir: None,
        docker_secret: None,
        default_path: KekLocator::default_path_in(&dir),
    };
    let loaded = crypto::load_or_create_with(&locator, &dir, &repo)
        .await
        .unwrap();
    let store = Arc::new(SecretStore::new(repo, loaded.kek));
    let settings = Settings::load(
        db.clone(),
        Arc::clone(&store),
        Arc::clone(&world.app.state.events),
        SettingsRegistry::production().build().unwrap(),
        Vec::new(),
    )
    .await
    .unwrap();
    let email = EmailService::new(
        db.clone(),
        Arc::clone(&store),
        Arc::clone(&settings),
        Some(PUBLIC_URL.to_owned()),
    );
    world.app.state = world
        .app
        .state
        .clone()
        .with_secrets((*store).clone())
        .with_settings(settings)
        .with_email(Arc::clone(&email));
    let mailer_password = password();
    let fake = FakeSmtp::start(Behavior::with_account("mailer", &mailer_password)).await;
    let rig = Rig {
        world,
        email,
        fake,
        db,
        mailer_password,
        seen: AtomicUsize::new(0),
    };
    rig.configure().await;
    rig
}

impl Rig {
    async fn admin(&self, method: Method, path: &str, body: Option<Value>) -> Reply {
        let mut call = Call::new(method, path).ip(78);
        call = call.cookie(&self.world.session_for(Who::Admin).await.unwrap());
        if let Some(body) = body {
            call = call.json(body);
        }
        self.world.app.send(call.build()).await
    }

    async fn patch(&self, body: Value) -> Reply {
        self.admin(Method::PATCH, "/api/v1/settings", Some(body))
            .await
    }

    /// What the public providers listing says about self-registration.
    async fn advertised(&self) -> Value {
        let reply = self
            .world
            .app
            .send(
                Call::new(Method::GET, "/api/v1/auth/providers")
                    .ip(79)
                    .build(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        reply.body["registration_enabled"].clone()
    }

    async fn configure(&self) {
        let reply = self
            .patch(json!({
                "smtp.host": "127.0.0.1",
                "smtp.port": self.fake.port,
                "smtp.tls_mode": "insecure_plain",
                "smtp.username": "mailer",
                "smtp.password": self.mailer_password,
                "smtp.from_address": "gameweaver@example.com",
                "smtp.timeout_secs": 5,
            }))
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    }

    /// Deliver a test message so SMTP counts as verified.
    async fn verify_smtp(&self) {
        let reply = self
            .admin(
                Method::POST,
                "/api/v1/admin/smtp/test",
                Some(json!({ "to": "probe@example.com" })),
            )
            .await;
        assert_eq!(reply.body["status"], "verified", "{}", reply.body);
        assert!(self.email.is_ready().await);
        self.seen
            .store(self.fake.messages().len(), Ordering::SeqCst);
    }

    /// Verify SMTP and turn registration on through the API.
    async fn open(&self) {
        self.verify_smtp().await;
        let reply = self.patch(json!({ REGISTRATION: true })).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    }

    /// Let the accepted requests finish, send what they queued and return the new messages.
    async fn mails(&self) -> Vec<Received> {
        self.world.app.state.auth.mail_settled().await;
        let later = now() + time::Duration::seconds(1);
        self.email
            .process_due(later, &OutboxOptions::default(), &CancellationToken::new())
            .await
            .unwrap();
        let all = self.fake.messages();
        let before = self.seen.swap(all.len(), Ordering::SeqCst);
        all[before..].to_vec()
    }

    async fn register(&self, ip: u8, username: &str, email: &str, secret: &str) -> Reply {
        self.world
            .app
            .send(
                Call::post("/api/v1/auth/register")
                    .ip(ip)
                    .json(json!({ "username": username, "email": email, "password": secret }))
                    .build(),
            )
            .await
    }

    async fn confirm(&self, ip: u8, token: &str) -> Reply {
        self.world
            .app
            .send(
                Call::post("/api/v1/auth/verify-email")
                    .ip(ip)
                    .json(json!({ "token": token }))
                    .build(),
            )
            .await
    }

    async fn find(&self, login: &str) -> Option<UserRow> {
        SqlUserRepo::new(self.db.clone())
            .find_by_login(login)
            .await
            .unwrap()
    }

    async fn usernames(&self) -> Vec<String> {
        let mut names = texts(&self.db, "SELECT username FROM users").await;
        names.sort();
        names
    }

    /// An account without roles and with a confirmed address.
    async fn confirmed_account(&self, name: &str) -> (UserRow, String) {
        let (user, secret) = self.world.app.user_with_roles(name, &[]).await;
        let (repo, id, mail) = (
            SqlUserRepo::new(self.db.clone()),
            user.id.clone(),
            user.email.clone().unwrap(),
        );
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    repo.verify_email_in(tx, &id, &mail, LONG_AGO)
                        .await
                        .map(|_| ())
                })
            })
            .await
            .unwrap();
        (user, secret)
    }

    fn audit_text(&self) -> String {
        format!("{:?}", self.world.app.audit.events())
    }
}

fn token_in(mail: &Received) -> String {
    let text = mail.data.replace("=\r\n", "").replace("=3D", "=");
    let start = text.find("#token=").expect("a link with a token") + "#token=".len();
    text[start..start + 64].to_owned()
}

fn recipient(mail: &Received) -> String {
    mail.to.join(",")
}

async fn texts(db: &Db, sql: &'static str) -> Vec<String> {
    match db {
        Db::Sqlite(p) => sqlx::query_scalar(sql).fetch_all(&p.reader).await.unwrap(),
        Db::Postgres(p) => sqlx::query_scalar(sql).fetch_all(&p.pool).await.unwrap(),
    }
}

async fn execute(db: &Db, sql: &'static str) {
    match db {
        Db::Sqlite(p) => {
            sqlx::query(sql).execute(&p.writer).await.unwrap();
        }
        Db::Postgres(p) => {
            sqlx::query(sql).execute(&p.pool).await.unwrap();
        }
    }
}

/// The body of an error reply without the id of its request.
fn stripped(reply: &Reply) -> (StatusCode, Value) {
    let mut body = reply.body.clone();
    if let Some(object) = body.as_object_mut() {
        object.remove("request_id");
    }
    (reply.status, body)
}

/// Rounds of refused sign-ins, interleaved so that load on the machine falls on every kind.
const TIMING_ROUNDS: u8 = 5;

/// How long refused sign-ins take: the right password of an unconfirmed account, unknown
/// names, and an over-long password, which is refused before any lookup or hash.
struct SignInTimes {
    pending: Vec<Duration>,
    unknown: Vec<Duration>,
    unhashed: Vec<Duration>,
}

impl SignInTimes {
    /// Each round signs in as `alice` by name and by address with `secret`, as two unknown
    /// names, and once with an over-long password, each from its own address. Takes seven
    /// attempts from `alice`'s throttle bucket including the two earlier refusals, so the
    /// right password still gets through after confirming.
    async fn measure(rig: &Rig, secret: &str) -> Self {
        // A started server computes the dummy hash up front; the test app is never started.
        rig.world.app.state.auth.passwords.warm_up().await;
        let over_long = "x".repeat(MAX_PASSWORD_CHARS + 1);
        let mut times = Self {
            pending: Vec::new(),
            unknown: Vec::new(),
            unhashed: Vec::new(),
        };
        for round in 0..TIMING_ROUNDS {
            let ip = 100 + round * 5;
            let nobody = format!("nobody{round}");
            let nobody_mail = format!("{nobody}@example.com");
            let pairs = [
                ("alice", nobody.as_str()),
                ("alice@example.com", nobody_mail.as_str()),
            ];
            for (i, (pending_login, unknown_login)) in (0_u8..).zip(pairs) {
                let ip = ip + i * 2;
                // Odd rounds time the unknown name first, so neither kind keeps the same place
                // in a pattern a loaded machine may impose on back-to-back requests.
                if round % 2 == 0 {
                    times
                        .pending
                        .push(timed(rig, pending_login, secret, ip).await);
                    let unknown = timed(rig, unknown_login, &password(), ip + 1).await;
                    times.unknown.push(unknown);
                } else {
                    let unknown = timed(rig, unknown_login, &password(), ip + 1).await;
                    times.unknown.push(unknown);
                    times
                        .pending
                        .push(timed(rig, pending_login, secret, ip).await);
                }
            }
            let ghost = format!("ghost{round}");
            times
                .unhashed
                .push(timed(rig, &ghost, &over_long, ip + 4).await);
        }
        times
    }

    /// The hash work of a refusal is what it takes beyond a refusal that does none. Both an
    /// unconfirmed account and an unknown name must do it, and they must differ by less than
    /// half of it: skipping the hash on one path, or hashing twice, fails. Load only ever adds
    /// time, so each kind is judged by its fastest sample.
    fn assert_alike(&self) {
        let fastest = |samples: &[Duration]| samples.iter().copied().min().unwrap();
        let pending = fastest(&self.pending);
        let unknown = fastest(&self.unknown);
        let unhashed = fastest(&self.unhashed);
        let work = pending.min(unknown).saturating_sub(unhashed);
        assert!(
            pending.abs_diff(unknown) * 2 < work,
            "fastest: pending {pending:?}, unknown {unknown:?}, without hashing {unhashed:?}; \
             all: {:?} {:?} {:?}",
            self.pending,
            self.unknown,
            self.unhashed
        );
    }
}

async fn timed(rig: &Rig, login: &str, secret: &str, ip: u8) -> Duration {
    let started = Instant::now();
    let (reply, cookie) = rig.world.app.login(login, secret, ip).await;
    let elapsed = started.elapsed();
    assert_eq!(
        reply.status,
        StatusCode::UNAUTHORIZED,
        "{login}: {}",
        reply.body
    );
    assert!(cookie.is_none_or(|c| c.is_empty()));
    elapsed
}

#[tokio::test(flavor = "multi_thread")]
async fn registration_is_404_while_off_and_turning_it_on_needs_verified_smtp() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let secret = password();
        let closed = rig
            .register(11, "alice", "alice@example.com", &secret)
            .await;
        assert_eq!(closed.status, StatusCode::NOT_FOUND);
        assert_eq!(rig.advertised().await, json!(false));

        // SMTP is configured but not verified: the setting stays off.
        let refused = rig.patch(json!({ REGISTRATION: true })).await;
        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
        assert_eq!(refused.body["code"], "smtp_not_ready");
        let still = rig
            .register(12, "alice", "alice@example.com", &secret)
            .await;
        assert_eq!(still.status, StatusCode::NOT_FOUND);

        rig.verify_smtp().await;
        let opened = rig.patch(json!({ REGISTRATION: true })).await;
        assert_eq!(opened.status, StatusCode::OK, "{}", opened.body);
        assert_eq!(rig.advertised().await, json!(true));
        let accepted = rig
            .register(13, "alice", "alice@example.com", &secret)
            .await;
        assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.body);

        // Turning it off needs no email.
        let closed = rig.patch(json!({ REGISTRATION: false })).await;
        assert_eq!(closed.status, StatusCode::OK);
        assert_eq!(rig.advertised().await, json!(false));
        let off = rig.register(14, "bob", "bob@example.com", &secret).await;
        assert_eq!(off.status, StatusCode::NOT_FOUND);
        assert!(rig.audit_text().contains("setting.update"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sso_only_mode_refuses_registration() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        rig.open().await;
        let settings = rig.world.app.state.settings().unwrap();
        let change = BTreeMap::from([("auth.sso_only".to_owned(), json!(true))]);
        let prepared = settings.prepare(&change).map_err(|_| ()).unwrap();
        settings.apply(prepared, None).await.unwrap();

        let reply = rig
            .register(15, "alice", "alice@example.com", &password())
            .await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert!(rig.find("alice").await.is_none());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_account_signs_in_only_after_confirming_and_then_has_no_roles() {
    with_each_backend(|db, _| async move {
        // Costlier than the other tests so the hash work stands out from request overhead.
        let rig = rig_with(db, |c| c.security.password_memory_kib = 4096).await;
        rig.open().await;
        let secret = password();
        let reply = rig
            .register(21, "Alice", " Alice@Example.com ", &secret)
            .await;
        assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
        let mails = rig.mails().await;
        assert_eq!(mails.len(), 1);
        assert!(recipient(&mails[0]).contains("alice@example.com"));
        assert!(
            mails[0]
                .data
                .contains(&format!("{PUBLIC_URL}/verify-email"))
        );
        let token = token_in(&mails[0]);
        for row in rig.email.outbox(None, 100).await.unwrap() {
            assert!(!row.payload_json.contains(&token));
        }
        assert!(!rig.audit_text().contains(&token));
        assert!(rig.audit_text().contains("auth.register"));

        let alice = rig.find("alice").await.expect("the account exists");
        assert_eq!(alice.email.as_deref(), Some("alice@example.com"));
        assert!(alice.email_verified_at.is_none());
        assert!(!alice.disabled);
        let roles = SqlRoleRepo::new(rig.db.clone())
            .roles_of_user(&alice.id)
            .await
            .unwrap();
        assert_eq!(roles.len(), 0);

        // Before confirming, the right password fails exactly like a wrong one or an
        // unknown name, and the time it takes is alike.
        let (pending, cookie) = rig.world.app.login("alice", &secret, 22).await;
        let (by_mail, _) = rig.world.app.login("alice@example.com", &secret, 23).await;
        let (wrong, _) = rig.world.app.login("alice", &password(), 24).await;
        let (unknown, _) = rig.world.app.login("nobody", &password(), 25).await;
        assert_eq!(pending.status, StatusCode::UNAUTHORIZED);
        assert!(cookie.is_none_or(|c| c.is_empty()));
        for other in [&by_mail, &wrong, &unknown] {
            assert_eq!(stripped(other), stripped(&pending));
        }
        SignInTimes::measure(&rig, &secret).await.assert_alike();

        // The existing confirmation flow lets the account in; the link works once.
        let confirmed = rig.confirm(26, &token).await;
        assert_eq!(confirmed.status, StatusCode::OK, "{}", confirmed.body);
        assert_eq!(confirmed.body["purpose"], "verify");
        assert!(rig.find("alice").await.unwrap().email_verified_at.is_some());
        let again = rig.confirm(27, &token).await;
        assert_eq!(again.status, StatusCode::BAD_REQUEST);
        let (signed_in, cookie) = rig.world.app.login("alice", &secret, 28).await;
        assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.body);
        assert_eq!(signed_in.body["user"]["email_verified"], true);
        let cookie = cookie.unwrap();
        assert_eq!(rig.world.app.session_status(&cookie).await, StatusCode::OK);
        let denied = rig
            .world
            .app
            .send(Call::get("/api/v1/roles").ip(29).cookie(&cookie).build())
            .await;
        assert_eq!(denied.status, StatusCode::FORBIDDEN);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_confirmation_mail_is_covered_by_resend() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        rig.open().await;
        let secret = password();
        rig.register(31, "erin", "erin@example.com", &secret).await;
        assert_eq!(rig.mails().await.len(), 1);
        let asked = rig
            .world
            .app
            .send(
                Call::post("/api/v1/auth/verify-email/resend")
                    .ip(32)
                    .json(json!({ "email": "erin@example.com" }))
                    .build(),
            )
            .await;
        assert_eq!(asked.status, StatusCode::ACCEPTED);
        let mails = rig.mails().await;
        assert_eq!(mails.len(), 1);
        let done = rig.confirm(33, &token_in(&mails[0])).await;
        assert_eq!(done.status, StatusCode::OK, "{}", done.body);
        let (signed_in, _) = rig.world.app.login("erin", &secret, 34).await;
        assert_eq!(signed_in.status, StatusCode::OK);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_taken_name_or_address_answers_alike_and_mails_no_existing_account() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        rig.open().await;
        let (carol, carol_secret) = rig.confirmed_account("carol").await;
        rig.world.app.user_with_roles("bob", &[]).await;
        let secret = password();
        rig.register(41, "dora", "dora@example.com", &secret).await;
        assert_eq!(rig.mails().await.len(), 1);
        let before = rig.usernames().await;

        let ask = |ip: u8, username: &'static str, email: &'static str| {
            let (rig, secret) = (&rig, password());
            async move {
                let started = Instant::now();
                let reply = rig.register(ip, username, email, &secret).await;
                (reply, started.elapsed())
            }
        };
        let (fresh, fresh_time) = ask(42, "fay", "fay@example.com").await;
        let (taken_name, taken_time) = ask(43, "carol", "other@example.com").await;
        let (taken_mail, _) = ask(44, "gina", "carol@example.com").await;
        let (both, _) = ask(45, "Carol", "Carol@Example.com").await;
        let (unconfirmed, _) = ask(46, "hank", "bob@example.com").await;
        let (pending_mail, _) = ask(47, "iris", "dora@example.com").await;
        let (pending_name, _) = ask(48, "dora", "jill@example.com").await;
        for reply in [
            &taken_name,
            &taken_mail,
            &both,
            &unconfirmed,
            &pending_mail,
            &pending_name,
        ] {
            assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
            assert_eq!(reply.body, fresh.body);
        }
        assert_eq!(fresh.status, StatusCode::ACCEPTED);
        assert!(
            fresh_time.abs_diff(taken_time) < Duration::from_millis(250),
            "{fresh_time:?} {taken_time:?}"
        );

        // Only the free name and address got an account and an email.
        let mails = rig.mails().await;
        assert_eq!(mails.len(), 1, "{mails:?}");
        assert!(recipient(&mails[0]).contains("fay@example.com"));
        let mut expected = before;
        expected.push("fay".to_owned());
        expected.sort();
        assert_eq!(rig.usernames().await, expected);

        // The existing accounts did not change.
        let after = rig.find("carol").await.unwrap();
        assert_eq!(after.id, carol.id);
        assert_eq!(after.email_verified_at.as_deref(), Some(LONG_AGO));
        let (signed_in, _) = rig.world.app.login("carol", &carol_secret, 49).await;
        assert_eq!(signed_in.status, StatusCode::OK);
        assert!(rig.find("bob").await.unwrap().email_verified_at.is_none());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn malformed_requests_are_refused_and_nothing_is_created_without_smtp() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        rig.open().await;
        let good = password();
        for (username, email, secret) in [
            ("a", "ok@example.com", good.as_str()),
            ("has space", "ok@example.com", good.as_str()),
            ("fine", "not an address", good.as_str()),
            ("fine", "ok@example.com", "short"),
        ] {
            let reply = rig.register(51, username, email, secret).await;
            assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{username} {email}");
        }
        let unknown_field = rig
            .world
            .app
            .send(
                Call::post("/api/v1/auth/register")
                    .ip(52)
                    .json(json!({ "username": "fine", "email": "ok@example.com", "password": good, "roles": ["admin"] }))
                    .build(),
            )
            .await;
        assert_eq!(unknown_field.status, StatusCode::BAD_REQUEST);
        assert!(rig.find("fine").await.is_none());

        // SMTP stops being verified: the answer stays the same and nothing is created.
        let reply = rig.patch(json!({ "smtp.from_name": "Changed" })).await;
        assert_eq!(reply.status, StatusCode::OK);
        assert!(!rig.email.is_ready().await);
        let silent = rig.register(53, "fine", "ok@example.com", &good).await;
        assert_eq!(silent.status, StatusCode::ACCEPTED);
        assert!(rig.mails().await.is_empty());
        assert!(rig.find("fine").await.is_none());
        assert_eq!(rig.email.outbox(None, 100).await.unwrap().len(), 0);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_are_limited_per_address_and_per_client() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        rig.open().await;
        let secret = password();

        // One address gets three emails per window however many clients ask; the answer
        // never changes. The account is removed between rounds so each request could send.
        let mut bodies = Vec::new();
        let mut sent = Vec::new();
        for round in 0..5_u8 {
            let reply = rig
                .register(60 + round, "kim", "kim@example.com", &secret)
                .await;
            assert_eq!(reply.status, StatusCode::ACCEPTED);
            bodies.push(reply.body);
            sent.push(rig.mails().await.len());
            execute(&rig.db, "DELETE FROM users WHERE username = 'kim'").await;
        }
        assert!(bodies.iter().all(|body| *body == bodies[0]));
        assert_eq!(sent, [1, 1, 1, 0, 0]);

        // One client asking for different addresses is stopped after its burst.
        let mut statuses = Vec::new();
        for n in 0..8 {
            let reply = rig
                .register(
                    70,
                    &format!("user{n}"),
                    &format!("user{n}@example.com"),
                    &secret,
                )
                .await;
            statuses.push(reply.status);
        }
        assert_eq!(statuses[0], StatusCode::ACCEPTED);
        assert_eq!(statuses[7], StatusCode::TOO_MANY_REQUESTS);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pending_account_counts_as_a_failure_for_the_sign_in_limit() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        rig.open().await;
        let secret = password();
        rig.register(81, "dave", "dave@example.com", &secret).await;
        rig.world.app.state.auth.mail_settled().await;
        let mut statuses = Vec::new();
        for ip in 82..=93 {
            let (reply, _) = rig.world.app.login("dave", &secret, ip).await;
            statuses.push(reply.status);
        }
        assert!(
            statuses[..10]
                .iter()
                .all(|s| *s == StatusCode::UNAUTHORIZED),
            "{statuses:?}"
        );
        assert_eq!(statuses[11], StatusCode::TOO_MANY_REQUESTS, "{statuses:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unconfirmed_accounts_are_removed_after_a_day_and_confirmed_ones_stay() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        rig.open().await;
        let secret = password();
        rig.register(101, "old", "old@example.com", &secret).await;
        rig.register(102, "young", "young@example.com", &secret)
            .await;
        rig.register(103, "done", "done@example.com", &secret).await;
        let mails = rig.mails().await;
        let done_mail = mails
            .iter()
            .find(|m| recipient(m).contains("done@example.com"))
            .unwrap();
        let confirmed = rig.confirm(104, &token_in(done_mail)).await;
        assert_eq!(confirmed.status, StatusCode::OK);
        let (existing, _) = rig.confirmed_account("keeper").await;

        // Only the registration of "old" is older than a day, and "done" is no longer pending.
        execute(
            &rig.db,
            "UPDATE pending_registrations SET created_at = '2026-01-01T00:00:00.000Z' WHERE user_id IN (SELECT id FROM users WHERE username IN ('old', 'done'))",
        )
        .await;
        let deps = JobDeps::new(
            rig.db.clone(),
            Arc::clone(&rig.world.app.state.config),
            Arc::clone(&rig.world.app.state.auth),
        )
        .unwrap();
        let ctx = JobContext {
            run_id: "test".into(),
            cancel: CancellationToken::new(),
            clock: Arc::new(TokioClock::starting_at(
                jiff::Timestamp::from_nanosecond(now().unix_timestamp_nanos()).unwrap(),
            )),
        };
        let job = SessionCleanup::new(&deps);
        assert_eq!(job.name(), "sessions.cleanup");
        let report = job.run(&ctx).await.unwrap();
        assert!(
            report.message.contains("1 unconfirmed registrations"),
            "{}",
            report.message
        );

        assert!(rig.find("old").await.is_none());
        assert!(rig.find("young").await.is_some());
        assert!(rig.find("done").await.is_some());
        assert!(rig.find("keeper").await.is_some());
        assert_eq!(existing.username, "keeper");
        // Its confirmation tokens went with it.
        let owners = texts(&rig.db, "SELECT user_id FROM email_tokens").await;
        assert!(owners.len() <= 1, "{owners:?}");
        // The address is free again.
        let again = rig.register(105, "old", "old@example.com", &secret).await;
        assert_eq!(again.status, StatusCode::ACCEPTED);
        rig.world.app.state.auth.mail_settled().await;
        assert!(rig.find("old").await.is_some());
    })
    .await;
}

fn new_account(ctx: &Ctx) -> Value {
    json!({
        "username": format!("new-{}", ctx.unique),
        "email": format!("new-{}@example.com", ctx.unique),
        "password": password(),
    })
}

fn empty(_: &Ctx) -> Value {
    json!({})
}

#[tokio::test(flavor = "multi_thread")]
async fn the_route_is_public_hidden_while_off_and_validates_while_on() {
    with_each_backend(|db, _| async move {
        use Relation::Own;
        use Who::{Admin, Anonymous, Unrelated};
        let rig = rig(db).await;
        let path = "/api/v1/auth/register";
        let post = Method::POST;
        let hidden = |who| case(post.clone(), path, who, Own, StatusCode::NOT_FOUND);
        authz_cases(
            &rig.world,
            &[
                hidden(Anonymous).with_body(new_account),
                hidden(Unrelated).with_body(new_account),
                hidden(Admin).with_body(new_account),
                hidden(Anonymous).with_body(empty),
            ],
        )
        .await;

        rig.open().await;
        let accepted = StatusCode::ACCEPTED;
        let cases: Vec<Case> = vec![
            case(post.clone(), path, Anonymous, Own, accepted).with_body(new_account),
            case(post.clone(), path, Unrelated, Own, accepted).with_body(new_account),
            case(post.clone(), path, Admin, Own, accepted).with_body(new_account),
            case(post.clone(), path, Anonymous, Own, StatusCode::BAD_REQUEST).with_body(empty),
        ];
        authz_cases(&rig.world, &cases).await;
    })
    .await;
}
