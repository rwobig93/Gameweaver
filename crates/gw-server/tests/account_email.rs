//! The account email flows against an in-process SMTP server: password reset requests,
//! email confirmation and change, and invitations, with their authorization, throttling and
//! the rule that no response reveals which addresses have accounts.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;
#[path = "support/smtp.rs"]
mod smtp;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use auth_support::{Call, Reply, password};
use authz::{Case, Ctx, Relation, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::roles::{ADMIN_ROLE_ID, OPERATOR_ROLE_ID, RoleRepo, SqlRoleRepo, VIEWER_ROLE_ID};
use gw_db::repo::secrets::SqlSecretRepo;
use gw_db::repo::users::{ResetTokenRow, SqlUserRepo, UserRepo, UserRow};
use gw_server::auth::password_reset::EMAILED_RESET_TTL;
use gw_server::auth::{OpaqueToken, now, timestamp};
use gw_server::crypto::{self, KekLocator, SecretStore};
use gw_server::email::{EmailService, OutboxOptions};
use gw_server::rbac::catalog::Verb;
use gw_server::settings::{Settings, SettingsRegistry};
use harness::with_each_backend;
use serde_json::{Value, json};
use smtp::{Behavior, FakeSmtp, Received};
use tokio_util::sync::CancellationToken;

const PUBLIC_URL: &str = "https://gw.test";
const INVITER: &str = "inviter";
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

/// A world with the email service attached and a person who holds `user.manage` plus the
/// Viewer role. SMTP is configured but not yet verified.
async fn rig(db: Db) -> Rig {
    let mut world = World::new(db.clone()).await;
    world
        .add_user(INVITER, &[VIEWER_ROLE_ID], &[Verb::UserManage])
        .await;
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

    async fn configure(&self) {
        let reply = self
            .admin(
                Method::PATCH,
                "/api/v1/settings",
                Some(json!({
                    "smtp.host": "127.0.0.1",
                    "smtp.port": self.fake.port,
                    "smtp.tls_mode": "insecure_plain",
                    "smtp.username": "mailer",
                    "smtp.password": self.mailer_password,
                    "smtp.from_address": "gameweaver@example.com",
                    "smtp.timeout_secs": 5,
                })),
            )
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

    /// Change a sender setting, which drops the status back to configured.
    async fn break_smtp(&self) {
        let reply = self
            .admin(
                Method::PATCH,
                "/api/v1/settings",
                Some(json!({ "smtp.from_name": "Changed" })),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK);
        assert!(!self.email.is_ready().await);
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

    async fn queued(&self) -> usize {
        self.world.app.state.auth.mail_settled().await;
        self.email.outbox(None, 100).await.unwrap().len()
    }

    async fn post(&self, path: &str, ip: u8, body: Value) -> Reply {
        self.world
            .app
            .send(Call::post(path).ip(ip).json(body).build())
            .await
    }

    async fn post_as(&self, cookie: &str, path: &str, ip: u8, body: Value) -> Reply {
        self.world
            .app
            .send(Call::post(path).ip(ip).cookie(cookie).json(body).build())
            .await
    }

    /// An account without roles; `verified` marks its address as confirmed.
    async fn account(&self, name: &str, verified: bool) -> (UserRow, String) {
        let (user, secret) = self.world.app.user_with_roles(name, &[]).await;
        if verified {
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
        }
        (user, secret)
    }

    async fn user(&self, id: &str) -> UserRow {
        SqlUserRepo::new(self.db.clone()).get(id).await.unwrap()
    }

    /// Everything the audit trail recorded, as text.
    fn audit_text(&self) -> String {
        format!("{:?}", self.world.app.audit.events())
    }
}

/// The token of the link in `mail`.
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

async fn hashes(db: &Db, sql: &'static str) -> Vec<Vec<u8>> {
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

/// Assert that `token` is stored only as its hash: not in the tables of this feature, not in
/// the queue's public payloads and not in the audit trail.
async fn assert_token_not_stored(rig: &Rig, token: &str) {
    for sql in [
        "SELECT token_hash FROM password_reset_tokens",
        "SELECT token_hash FROM email_tokens",
        "SELECT token_hash FROM invitations",
    ] {
        for stored in hashes(&rig.db, sql).await {
            assert_ne!(stored, token.as_bytes(), "{sql}");
            assert_eq!(stored.len(), 32, "{sql}");
        }
    }
    for row in rig.email.outbox(None, 100).await.unwrap() {
        assert!(!row.payload_json.contains(token));
    }
    assert!(!rig.audit_text().contains(token));
}

#[tokio::test(flavor = "multi_thread")]
async fn forgot_answers_alike_and_mails_only_a_verified_enabled_account() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        rig.verify_smtp().await;
        rig.account("alice", true).await;
        rig.account("bob", false).await;
        let (carol, _) = rig.account("carol", true).await;
        // A disabled account gets nothing, even with a confirmed address.
        let (users, id) = (SqlUserRepo::new(rig.db.clone()), carol.id.clone());
        rig.db
            .tx(move |tx| {
                Box::pin(async move { users.set_disabled_in(tx, &id, true, LONG_AGO).await })
            })
            .await
            .unwrap();

        let timed = |ip: u8, email: &'static str| {
            let rig = &rig;
            async move {
                let started = Instant::now();
                let reply = rig
                    .post("/api/v1/auth/forgot", ip, json!({ "email": email }))
                    .await;
                (reply, started.elapsed())
            }
        };
        let (known, known_time) = timed(11, "alice@example.com").await;
        let (unknown, unknown_time) = timed(12, "nobody@example.com").await;
        let (unverified, _) = timed(13, "bob@example.com").await;
        let (disabled, _) = timed(14, "carol@example.com").await;
        let (shouting, _) = timed(15, "  ALICE@Example.com ").await;
        for reply in [&known, &unknown, &unverified, &disabled, &shouting] {
            assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
            assert_eq!(reply.body, known.body);
        }
        let gap = known_time.abs_diff(unknown_time);
        assert!(
            gap < Duration::from_millis(250),
            "{known_time:?} {unknown_time:?}"
        );

        let mails = rig.mails().await;
        // The two requests for alice (one in other letters) are the only ones that send.
        assert_eq!(mails.len(), 2, "only alice gets messages");
        for mail in &mails {
            assert!(recipient(mail).contains("alice@example.com"));
            assert!(mail.data.contains(PUBLIC_URL));
        }

        // A malformed address is a validation error, which says nothing about accounts.
        let bad = rig
            .post(
                "/api/v1/auth/forgot",
                16,
                json!({ "email": "not an address" }),
            )
            .await;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reset_link_works_once_expires_and_ends_every_session() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        rig.verify_smtp().await;
        let (alice, old) = rig.account("alice", true).await;
        let (_, first) = rig.world.app.login("alice", &old, 31).await;
        let (_, second) = rig.world.app.login("alice", &old, 32).await;
        let (first, second) = (first.unwrap(), second.unwrap());
        assert_eq!(rig.world.app.session_status(&first).await, StatusCode::OK);

        rig.post(
            "/api/v1/auth/forgot",
            33,
            json!({ "email": "alice@example.com" }),
        )
        .await;
        let mails = rig.mails().await;
        let token = token_in(&mails[0]);
        assert!(mails[0].data.contains("/reset-password"));
        assert_token_not_stored(&rig, &token).await;
        // A link sent by email lives 30 minutes.
        assert_eq!(EMAILED_RESET_TTL, Duration::from_mins(30));
        let expiry = texts(&rig.db, "SELECT expires_at FROM password_reset_tokens").await;
        let deadline = gw_server::auth::parse_timestamp(&expiry[0]).unwrap();
        let left = deadline - now();
        assert!(
            left > time::Duration::minutes(29) && left <= time::Duration::minutes(30),
            "{left}"
        );

        let fresh = password();
        let redeem = |token: String, secret: String| {
            let rig = &rig;
            async move {
                rig.post(
                    "/api/v1/auth/reset",
                    34,
                    json!({ "token": token, "password": secret }),
                )
                .await
            }
        };
        let done = redeem(token.clone(), fresh.clone()).await;
        assert_eq!(done.status, StatusCode::NO_CONTENT, "{}", done.body);
        for cookie in [&first, &second] {
            assert_eq!(
                rig.world.app.session_status(cookie).await,
                StatusCode::UNAUTHORIZED
            );
        }
        let (signed_in, _) = rig.world.app.login("alice", &fresh, 35).await;
        assert_eq!(signed_in.status, StatusCode::OK);
        let (rejected, _) = rig.world.app.login("alice", &old, 36).await;
        assert_eq!(rejected.status, StatusCode::UNAUTHORIZED);

        // The link cannot be used again.
        let again = redeem(token, password()).await;
        assert_eq!(again.status, StatusCode::BAD_REQUEST);

        // An expired link is refused.
        let late = OpaqueToken::generate().unwrap();
        let row = ResetTokenRow {
            token_hash: late.hash().to_vec(),
            user_id: alice.id.clone(),
            created_by: "self-service".into(),
            created_at: timestamp(now() - time::Duration::hours(2)),
            expires_at: timestamp(now() - time::Duration::hours(1)),
        };
        let (users, insert) = (SqlUserRepo::new(rig.db.clone()), row);
        rig.db
            .tx(move |tx| Box::pin(async move { users.insert_reset_token_in(tx, &insert).await }))
            .await
            .unwrap();
        let expired = redeem(late.to_hex().to_string(), password()).await;
        assert_eq!(expired.status, StatusCode::BAD_REQUEST);
        assert!(rig.audit_text().contains("auth.password_forgot"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_are_limited_per_address_and_per_client() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        rig.verify_smtp().await;
        rig.account("alice", true).await;
        let ask = |ip: u8| {
            let rig = &rig;
            async move {
                rig.post(
                    "/api/v1/auth/forgot",
                    ip,
                    json!({ "email": "alice@example.com" }),
                )
                .await
            }
        };
        // Different clients: every answer is the same, but only three emails go out.
        let mut bodies = Vec::new();
        for ip in 41..=46 {
            let reply = ask(ip).await;
            assert_eq!(reply.status, StatusCode::ACCEPTED);
            bodies.push(reply.body);
        }
        assert!(bodies.iter().all(|body| *body == bodies[0]));
        assert_eq!(rig.mails().await.len(), 3);

        // One client asking for different addresses is stopped after its burst.
        let mut statuses = Vec::new();
        for n in 0..8 {
            let reply = rig
                .post(
                    "/api/v1/auth/forgot",
                    50,
                    json!({ "email": format!("user{n}@example.com") }),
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
async fn without_verified_smtp_admins_are_told_and_anonymous_callers_are_not() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let (alice, secret) = rig.account("alice", true).await;
        let (_, cookie) = rig.world.app.login("alice", &secret, 51).await;
        let cookie = cookie.unwrap();

        let forgot = rig
            .post(
                "/api/v1/auth/forgot",
                52,
                json!({ "email": "alice@example.com" }),
            )
            .await;
        let unknown = rig
            .post(
                "/api/v1/auth/forgot",
                53,
                json!({ "email": "nobody@example.com" }),
            )
            .await;
        assert_eq!(forgot.status, StatusCode::ACCEPTED);
        assert_eq!(
            (unknown.status, &unknown.body),
            (forgot.status, &forgot.body)
        );
        let resend = rig
            .post(
                "/api/v1/auth/verify-email/resend",
                54,
                json!({ "email": "alice@example.com" }),
            )
            .await;
        assert_eq!(resend.status, StatusCode::ACCEPTED);
        assert_eq!(
            rig.queued().await,
            0,
            "nothing is queued while SMTP is unverified"
        );

        let invite = rig
            .admin(
                Method::POST,
                "/api/v1/invitations",
                Some(json!({ "email": "new@example.com", "roles": [] })),
            )
            .await;
        assert_eq!(invite.status, StatusCode::CONFLICT);
        assert_eq!(invite.body["code"], "smtp_not_ready");
        let change = rig
            .post_as(
                &cookie,
                "/api/v1/me/email",
                55,
                json!({ "email": "other@example.com", "current_password": secret }),
            )
            .await;
        assert_eq!(change.status, StatusCode::CONFLICT);
        assert_eq!(change.body["code"], "smtp_not_ready");
        let accept = rig
            .post(
                "/api/v1/invitations/accept",
                56,
                json!({ "token": "0".repeat(64), "username": "newbie", "password": password() }),
            )
            .await;
        assert_eq!(accept.status, StatusCode::CONFLICT);
        assert_eq!(accept.body["code"], "smtp_not_ready");
        assert_eq!(rig.user(&alice.id).await.email, alice.email);
    })
    .await;
}

fn invitation_body(email: &str, roles: &[&str]) -> Value {
    json!({ "email": email, "roles": roles })
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_creates_a_confirmed_account_once() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        // Before SMTP is verified nothing can be created.
        let early = rig
            .admin(
                Method::POST,
                "/api/v1/invitations",
                Some(invitation_body("new@example.com", &[VIEWER_ROLE_ID])),
            )
            .await;
        assert_eq!(early.status, StatusCode::CONFLICT);
        assert_eq!(early.body["code"], "smtp_not_ready");

        rig.verify_smtp().await;
        let made = rig
            .admin(
                Method::POST,
                "/api/v1/invitations",
                Some(invitation_body("New@Example.com", &[VIEWER_ROLE_ID])),
            )
            .await;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        assert_eq!(made.body["email"], "new@example.com");
        assert_eq!(made.body["roles"], json!([VIEWER_ROLE_ID]));
        assert!(made.body.get("token").is_none());
        let mails = rig.mails().await;
        assert_eq!(mails.len(), 1);
        assert!(recipient(&mails[0]).contains("new@example.com"));
        assert!(
            mails[0]
                .data
                .contains(&format!("{PUBLIC_URL}/accept-invitation"))
        );
        let token = token_in(&mails[0]);
        assert_token_not_stored(&rig, &token).await;

        let listed = rig.admin(Method::GET, "/api/v1/invitations", None).await;
        assert_eq!(listed.body.as_array().unwrap().len(), 1);
        assert!(!listed.body.to_string().contains(&token));

        // A duplicate invitation and an address with an account are conflicts.
        for email in ["new@example.com", "w-admin@example.com"] {
            let dup = rig
                .admin(
                    Method::POST,
                    "/api/v1/invitations",
                    Some(invitation_body(email, &[])),
                )
                .await;
            assert_eq!(dup.status, StatusCode::CONFLICT, "{email}");
        }

        // A wrong token and a taken username leave the invitation usable.
        let accept = |token: &str, username: &str, ip: u8| {
            let (rig, token, username) = (&rig, token.to_owned(), username.to_owned());
            async move {
                rig.post(
                    "/api/v1/invitations/accept",
                    ip,
                    json!({ "token": token, "username": username, "password": password() }),
                )
                .await
            }
        };
        let wrong = accept(&"a".repeat(64), "newbie", 61).await;
        assert_eq!(wrong.status, StatusCode::BAD_REQUEST);
        let clash = accept(&token, "w-admin", 62).await;
        assert_eq!(clash.status, StatusCode::CONFLICT);

        let secret = password();
        let done = rig
            .post(
                "/api/v1/invitations/accept",
                63,
                json!({ "token": token, "username": "Newbie", "password": secret }),
            )
            .await;
        assert_eq!(done.status, StatusCode::CREATED, "{}", done.body);
        assert_eq!(done.body["user"]["username"], "newbie");
        assert_eq!(done.body["user"]["email_verified"], true);
        let roles = SqlRoleRepo::new(rig.db.clone())
            .roles_of_user(done.body["user"]["id"].as_str().unwrap())
            .await
            .unwrap();
        assert_eq!(
            roles.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            [VIEWER_ROLE_ID]
        );
        let (signed_in, _) = rig.world.app.login("newbie", &secret, 64).await;
        assert_eq!(signed_in.status, StatusCode::OK);

        // The link works once, and the invitation is gone.
        let again = accept(&token, "other", 65).await;
        assert_eq!(again.status, StatusCode::BAD_REQUEST);
        let listed = rig.admin(Method::GET, "/api/v1/invitations", None).await;
        assert_eq!(listed.body.as_array().unwrap().len(), 0);
        assert!(rig.audit_text().contains("user.invite_accept"));
        assert!(!rig.audit_text().contains(&token));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_can_expire_be_resent_and_be_revoked() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        rig.verify_smtp().await;
        let make = |email: &'static str| {
            let rig = &rig;
            async move {
                let reply = rig
                    .admin(
                        Method::POST,
                        "/api/v1/invitations",
                        Some(invitation_body(email, &[])),
                    )
                    .await;
                assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
                reply.body["id"].as_str().unwrap().to_owned()
            }
        };
        let id = make("late@example.com").await;
        let first = token_in(&rig.mails().await[0]);

        execute(
            &rig.db,
            "UPDATE invitations SET expires_at = '2020-01-01T00:00:00.000Z'",
        )
        .await;
        let accept = |token: &str, ip: u8| {
            let (rig, token) = (&rig, token.to_owned());
            async move {
                rig.post(
                    "/api/v1/invitations/accept",
                    ip,
                    json!({ "token": token, "username": "latecomer", "password": password() }),
                )
                .await
            }
        };
        assert_eq!(accept(&first, 71).await.status, StatusCode::BAD_REQUEST);
        let listed = rig.admin(Method::GET, "/api/v1/invitations", None).await;
        assert_eq!(listed.body[0]["expired"], true);

        // Sending it again renews it with a new link; the old link stays dead.
        let resent = rig
            .admin(
                Method::POST,
                &format!("/api/v1/invitations/{id}/resend"),
                None,
            )
            .await;
        assert_eq!(resent.status, StatusCode::OK, "{}", resent.body);
        assert_eq!(resent.body["expired"], false);
        let second = token_in(&rig.mails().await[0]);
        assert_ne!(first, second);
        assert_eq!(accept(&first, 72).await.status, StatusCode::BAD_REQUEST);
        assert_eq!(accept(&second, 73).await.status, StatusCode::CREATED);

        // Revoking ends the link.
        let other = make("gone@example.com").await;
        let token = token_in(&rig.mails().await[0]);
        let revoked = rig
            .admin(
                Method::DELETE,
                &format!("/api/v1/invitations/{other}"),
                None,
            )
            .await;
        assert_eq!(revoked.status, StatusCode::NO_CONTENT);
        assert_eq!(accept(&token, 74).await.status, StatusCode::BAD_REQUEST);
        let again = rig
            .admin(
                Method::DELETE,
                &format!("/api/v1/invitations/{other}"),
                None,
            )
            .await;
        assert_eq!(again.status, StatusCode::NOT_FOUND);

        // A link that is already out stops working once SMTP is no longer verified.
        make("held@example.com").await;
        let token = token_in(&rig.mails().await[0]);
        rig.break_smtp().await;
        let blocked = accept(&token, 75).await;
        assert_eq!(blocked.status, StatusCode::CONFLICT);
        assert_eq!(blocked.body["code"], "smtp_not_ready");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn invitations_stay_within_what_the_inviter_holds() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        rig.verify_smtp().await;
        let invite = |email: &'static str, roles: Vec<&'static str>| {
            let rig = &rig;
            async move {
                let cookie = rig.world.session_for(Who::Named(INVITER)).await.unwrap();
                rig.post_as(
                    &cookie,
                    "/api/v1/invitations",
                    80,
                    json!({ "email": email, "roles": roles }),
                )
                .await
            }
        };

        // The Admin role needs an Admin; a role with verbs the inviter lacks is refused.
        for (email, role) in [
            ("a@example.com", ADMIN_ROLE_ID),
            ("b@example.com", OPERATOR_ROLE_ID),
        ] {
            let refused = invite(email, vec![role]).await;
            assert_eq!(refused.status, StatusCode::FORBIDDEN, "{role}");
            assert_eq!(refused.body["code"], "grant_exceeds_actor");
        }
        let mixed = invite("c@example.com", vec![VIEWER_ROLE_ID, OPERATOR_ROLE_ID]).await;
        assert_eq!(mixed.body["code"], "grant_exceeds_actor");
        let unknown = invite("d@example.com", vec!["no-such-role"]).await;
        assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
        assert_eq!(rig.queued().await, 0, "a refusal queues nothing");
        assert!(rig.audit_text().contains("user.invite"));

        // Roles within the inviter's verbs pass.
        let fine = invite("e@example.com", vec![VIEWER_ROLE_ID]).await;
        assert_eq!(fine.status, StatusCode::CREATED, "{}", fine.body);
        // Only an Admin can invite with the Admin role.
        let admin = rig
            .admin(
                Method::POST,
                "/api/v1/invitations",
                Some(invitation_body("f@example.com", &[ADMIN_ROLE_ID])),
            )
            .await;
        assert_eq!(admin.status, StatusCode::CREATED, "{}", admin.body);

        // At acceptance the inviter's current verbs count: with the Viewer role gone the
        // invitation cannot be accepted, and it still can once the role is back.
        let token = token_in(&rig.mails().await[0]);
        let inviter = rig.world.named[INVITER].0.id.clone();
        let change = |give: bool| {
            let (db, id) = (rig.db.clone(), inviter.clone());
            async move {
                let repo = SqlRoleRepo::new(db.clone());
                db.tx(move |tx| {
                    Box::pin(async move {
                        if give {
                            repo.assign_in(tx, &id, VIEWER_ROLE_ID, LONG_AGO)
                                .await
                                .map(|_| ())
                        } else {
                            repo.unassign_in(tx, &id, VIEWER_ROLE_ID).await.map(|_| ())
                        }
                    })
                })
                .await
                .unwrap();
            }
        };
        change(false).await;
        let accept = |ip: u8| {
            let (rig, token) = (&rig, token.clone());
            async move {
                rig.post(
                    "/api/v1/invitations/accept",
                    ip,
                    json!({ "token": token, "username": "viewer1", "password": password() }),
                )
                .await
            }
        };
        let refused = accept(81).await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN);
        assert_eq!(refused.body["code"], "grant_exceeds_actor");
        change(true).await;
        assert_eq!(accept(82).await.status, StatusCode::CREATED);
    })
    .await;
}

/// Give the Admin a confirmed authenticator, so step-up applies to their sessions.
async fn enroll_admin_mfa(rig: &Rig) {
    use gw_db::repo::mfa::{MfaRepo, MfaRow, SqlMfaRepo};
    use gw_db::repo::secrets::{SecretRepo, SecretRow};

    let sealed = SecretRow {
        id: gw_db::new_id(),
        key_id: "key".into(),
        wrapped_dek: vec![1; 60],
        nonce: vec![2; 12],
        ciphertext: vec![3; 24],
        aad_hash: vec![4; 32],
    };
    SqlSecretRepo::new(rig.db.clone())
        .insert(&sealed)
        .await
        .unwrap();
    let row = MfaRow {
        user_id: rig.world.admin.0.id.clone(),
        totp_secret_id: sealed.id,
        enabled_at: None,
        last_used_step: None,
        created_at: LONG_AGO.into(),
    };
    let (repo, user) = (SqlMfaRepo::new(rig.db.clone()), row.user_id.clone());
    rig.db
        .tx(move |tx| {
            Box::pin(async move {
                repo.insert_in(tx, &row).await?;
                repo.enable_in(tx, &user, LONG_AGO, 1).await
            })
        })
        .await
        .unwrap();
}

/// Mark the Admin's sessions as having passed the second factor `minutes` minutes ago.
async fn verified_ago(rig: &Rig, minutes: i64) {
    let at = timestamp(now() - time::Duration::minutes(minutes));
    let user = &rig.world.admin.0.id;
    let sql = "UPDATE sessions SET mfa_satisfied = $1, mfa_verified_at = $2 WHERE user_id = $3";
    match &rig.db {
        Db::Sqlite(p) => {
            sqlx::query(sql)
                .bind(true)
                .bind(&at)
                .bind(user)
                .execute(&p.writer)
                .await
                .unwrap();
        }
        Db::Postgres(p) => {
            sqlx::query(sql)
                .bind(true)
                .bind(&at)
                .bind(user)
                .execute(&p.pool)
                .await
                .unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn inviting_needs_a_fresh_second_factor_while_the_users_toggle_is_on() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        rig.verify_smtp().await;
        enroll_admin_mfa(&rig).await;
        let cookie = rig.world.session_for(Who::Admin).await.unwrap();
        verified_ago(&rig, 30).await;
        let stale = rig
            .post_as(
                &cookie,
                "/api/v1/invitations",
                90,
                invitation_body("g@example.com", &[]),
            )
            .await;
        assert_eq!(stale.status, StatusCode::FORBIDDEN);
        assert_eq!(stale.body["code"], "mfa_stepup_required");
        verified_ago(&rig, 1).await;
        let fresh = rig
            .post_as(
                &cookie,
                "/api/v1/invitations",
                90,
                invitation_body("g@example.com", &[]),
            )
            .await;
        assert_eq!(fresh.status, StatusCode::CREATED, "{}", fresh.body);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_email_change_applies_only_after_the_new_address_confirms() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        rig.verify_smtp().await;
        let (alice, secret) = rig.account("alice", true).await;
        let (bob, _) = rig.account("bob", true).await;
        let (_, one) = rig.world.app.login("alice", &secret, 100).await;
        let (_, two) = rig.world.app.login("alice", &secret, 101).await;
        let (one, two) = (one.unwrap(), two.unwrap());
        let change = |cookie: &str, email: &str, current: &str, ip: u8| {
            let (rig, cookie) = (&rig, cookie.to_owned());
            let body = json!({ "email": email, "current_password": current });
            async move { rig.post_as(&cookie, "/api/v1/me/email", ip, body).await }
        };

        let wrong = change(&one, "new@example.com", &password(), 102).await;
        assert_eq!(wrong.status, StatusCode::BAD_REQUEST);
        let same = change(&one, "alice@example.com", &secret, 103).await;
        assert_eq!(same.status, StatusCode::BAD_REQUEST);
        assert_eq!(rig.queued().await, 0);

        let asked = change(&one, "New@Example.com", &secret, 104).await;
        assert_eq!(asked.status, StatusCode::ACCEPTED, "{}", asked.body);
        let mails = rig.mails().await;
        assert_eq!(mails.len(), 1);
        assert!(recipient(&mails[0]).contains("new@example.com"));
        assert!(
            mails[0]
                .data
                .contains(&format!("{PUBLIC_URL}/verify-email"))
        );
        let token = token_in(&mails[0]);
        assert_token_not_stored(&rig, &token).await;
        // Nothing changed yet: the old address is still the account's address.
        assert_eq!(
            rig.user(&alice.id).await.email.as_deref(),
            Some("alice@example.com")
        );
        assert_eq!(rig.world.app.session_status(&two).await, StatusCode::OK);

        // Confirming applies the change and ends the other session, not the confirming one.
        let confirmed = rig
            .post_as(
                &one,
                "/api/v1/auth/verify-email",
                105,
                json!({ "token": token }),
            )
            .await;
        assert_eq!(confirmed.status, StatusCode::OK, "{}", confirmed.body);
        assert_eq!(confirmed.body["purpose"], "change_email");
        let after = rig.user(&alice.id).await;
        assert_eq!(after.email.as_deref(), Some("new@example.com"));
        assert!(after.email_verified_at.is_some());
        assert_eq!(rig.world.app.session_status(&one).await, StatusCode::OK);
        assert_eq!(
            rig.world.app.session_status(&two).await,
            StatusCode::UNAUTHORIZED
        );
        let notice = rig.mails().await;
        assert_eq!(notice.len(), 1);
        assert!(recipient(&notice[0]).contains("alice@example.com"));
        assert!(notice[0].data.contains("new@example.com"));
        assert!(rig.audit_text().contains("user.email_change"));
        assert!(!rig.audit_text().contains(&token));

        // The link works once.
        let again = rig
            .post("/api/v1/auth/verify-email", 106, json!({ "token": token }))
            .await;
        assert_eq!(again.status, StatusCode::BAD_REQUEST);

        // Asking for an address another account has looks the same and sends nothing.
        let busy = change(&one, "bob@example.com", &secret, 107).await;
        assert_eq!(busy.status, StatusCode::ACCEPTED);
        assert_eq!(busy.body, asked.body);
        assert_eq!(rig.mails().await.len(), 0);
        assert_eq!(
            rig.user(&bob.id).await.email.as_deref(),
            Some("bob@example.com")
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unconfirmed_address_is_confirmed_by_its_link() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        rig.verify_smtp().await;
        let (bob, _) = rig.account("bob", false).await;
        rig.account("carol", true).await;
        let ask = |email: &'static str, path: &'static str, ip: u8| {
            let rig = &rig;
            async move { rig.post(path, ip, json!({ "email": email })).await }
        };

        // Reset mail needs a confirmed address, so nothing goes to bob yet.
        ask("bob@example.com", "/api/v1/auth/forgot", 111).await;
        assert_eq!(rig.mails().await.len(), 0);

        let known = ask("bob@example.com", "/api/v1/auth/verify-email/resend", 112).await;
        let unknown = ask(
            "nobody@example.com",
            "/api/v1/auth/verify-email/resend",
            113,
        )
        .await;
        let confirmed = ask("carol@example.com", "/api/v1/auth/verify-email/resend", 114).await;
        for reply in [&known, &unknown, &confirmed] {
            assert_eq!(reply.status, StatusCode::ACCEPTED);
            assert_eq!(reply.body, known.body);
        }
        let mails = rig.mails().await;
        assert_eq!(
            mails.len(),
            1,
            "only the unconfirmed account gets a message"
        );
        assert!(recipient(&mails[0]).contains("bob@example.com"));
        let token = token_in(&mails[0]);
        assert_token_not_stored(&rig, &token).await;

        let done = rig
            .post("/api/v1/auth/verify-email", 115, json!({ "token": token }))
            .await;
        assert_eq!(done.status, StatusCode::OK, "{}", done.body);
        assert_eq!(done.body["purpose"], "verify");
        assert!(rig.user(&bob.id).await.email_verified_at.is_some());
        let again = rig
            .post("/api/v1/auth/verify-email", 116, json!({ "token": token }))
            .await;
        assert_eq!(again.status, StatusCode::BAD_REQUEST);

        // With a confirmed address the reset mail goes out.
        ask("bob@example.com", "/api/v1/auth/forgot", 117).await;
        assert_eq!(rig.mails().await.len(), 1);
    })
    .await;
}

fn forgot(_: &Ctx) -> Value {
    json!({ "email": "nobody@example.com" })
}

fn bad_token(_: &Ctx) -> Value {
    json!({ "token": "0".repeat(64) })
}

fn change_email(ctx: &Ctx) -> Value {
    let current = ctx
        .caller
        .as_ref()
        .map_or_else(String::new, |(_, pw)| pw.clone());
    json!({ "email": format!("moved-{}@example.com", ctx.unique), "current_password": current })
}

fn invite(ctx: &Ctx) -> Value {
    json!({ "email": format!("invitee-{}@example.com", ctx.unique), "roles": [] })
}

fn accept_bad(_: &Ctx) -> Value {
    json!({ "token": "0".repeat(64), "username": "nobody-here", "password": password() })
}

fn empty(_: &Ctx) -> Value {
    json!({})
}

#[tokio::test(flavor = "multi_thread")]
async fn routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        use Relation::{Own, Unknown};
        use Who::{Admin, Anonymous, Named, ServiceAccount, Unrelated};
        let rig = rig(db).await;
        rig.verify_smtp().await;
        let (ok, created, accepted, bad, unauth, forbidden, hidden) = (
            StatusCode::OK,
            StatusCode::CREATED,
            StatusCode::ACCEPTED,
            StatusCode::BAD_REQUEST,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
        );
        let post = Method::POST;
        let delete = Method::DELETE;
        let cases: Vec<Case> = vec![
            case(
                post.clone(),
                "/api/v1/auth/forgot",
                Anonymous,
                Own,
                accepted,
            )
            .with_body(forgot),
            case(
                post.clone(),
                "/api/v1/auth/forgot",
                Unrelated,
                Own,
                accepted,
            )
            .with_body(forgot),
            case(post.clone(), "/api/v1/auth/forgot", Anonymous, Own, bad).with_body(empty),
            case(
                post.clone(),
                "/api/v1/auth/verify-email",
                Anonymous,
                Own,
                bad,
            )
            .with_body(bad_token),
            case(
                post.clone(),
                "/api/v1/auth/verify-email/resend",
                Anonymous,
                Own,
                accepted,
            )
            .with_body(forgot),
            case(post.clone(), "/api/v1/me/email", Anonymous, Own, unauth).with_body(change_email),
            case(post.clone(), "/api/v1/me/email", Unrelated, Own, accepted)
                .with_body(change_email),
            // A token cannot change the address; it needs the browser session.
            case(
                post.clone(),
                "/api/v1/me/email",
                ServiceAccount,
                Own,
                forbidden,
            )
            .with_body(change_email),
            case(Method::GET, "/api/v1/invitations", Anonymous, Own, unauth),
            case(
                Method::GET,
                "/api/v1/invitations",
                Unrelated,
                Own,
                forbidden,
            ),
            case(
                Method::GET,
                "/api/v1/invitations",
                ServiceAccount,
                Own,
                forbidden,
            ),
            case(Method::GET, "/api/v1/invitations", Named(INVITER), Own, ok),
            case(Method::GET, "/api/v1/invitations", Admin, Own, ok),
            case(post.clone(), "/api/v1/invitations", Anonymous, Own, unauth).with_body(invite),
            case(
                post.clone(),
                "/api/v1/invitations",
                Unrelated,
                Own,
                forbidden,
            )
            .with_body(invite),
            case(
                post.clone(),
                "/api/v1/invitations",
                Named(INVITER),
                Own,
                created,
            )
            .with_body(invite),
            case(post.clone(), "/api/v1/invitations", Admin, Own, created).with_body(invite),
            case(
                post.clone(),
                "/api/v1/invitations/accept",
                Anonymous,
                Own,
                bad,
            )
            .with_body(accept_bad),
            case(
                post.clone(),
                "/api/v1/invitations/{user}/resend",
                Anonymous,
                Unknown,
                unauth,
            ),
            case(
                post.clone(),
                "/api/v1/invitations/{user}/resend",
                Unrelated,
                Unknown,
                forbidden,
            ),
            case(
                post.clone(),
                "/api/v1/invitations/{user}/resend",
                Admin,
                Unknown,
                hidden,
            ),
            case(
                delete.clone(),
                "/api/v1/invitations/{user}",
                Anonymous,
                Unknown,
                unauth,
            ),
            case(
                delete.clone(),
                "/api/v1/invitations/{user}",
                Unrelated,
                Unknown,
                forbidden,
            ),
            case(delete, "/api/v1/invitations/{user}", Admin, Unknown, hidden),
        ];
        authz_cases(&rig.world, &cases).await;
        rig.mails().await;
    })
    .await;
}
