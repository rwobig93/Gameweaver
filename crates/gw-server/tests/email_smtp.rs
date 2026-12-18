//! The email service against an in-process SMTP server: the settings, the staged check, the
//! test message, the derived status, the outbound queue with its retries and the
//! authorization of every route.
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
use std::time::Duration;

use auth_support::Call;
use authz::{Case, Ctx, Relation, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::roles::USER_ROLE_ID;
use gw_db::repo::secrets::{SecretRepo, SqlSecretRepo};
use gw_server::crypto::{self, KekLocator, SecretStore};
use gw_server::email::{
    EmailError, EmailService, EmailWorker, OutboxOptions, Outgoing, SmtpStatus, Template,
    TemplateError,
};
use gw_server::rbac::catalog::Verb;
use gw_server::settings::{Settings, SettingsRegistry};
use harness::with_each_backend;
use serde_json::{Value, json};
use smtp::{Behavior, FakeSmtp};
use time::OffsetDateTime;
use tokio_util::sync::CancellationToken;

const PUBLIC_URL: &str = "https://gw.test";
const STATUS: &str = "/api/v1/admin/smtp/status";
const VALIDATE: &str = "/api/v1/admin/smtp/validate";
const TEST: &str = "/api/v1/admin/smtp/test";
const OUTBOX: &str = "/api/v1/admin/smtp/outbox";
const UNKNOWN: &str = "/api/v1/admin/smtp/nothing";

struct Rig {
    world: World,
    email: Arc<EmailService>,
    store: Arc<SecretStore>,
    settings: Arc<Settings>,
    db: Db,
    password: String,
}

async fn rig(db: Db) -> Rig {
    let world = World::new(db.clone()).await;
    rig_in(world, db, Some(PUBLIC_URL)).await
}

async fn rig_in(mut world: World, db: Db, public_url: Option<&str>) -> Rig {
    world
        .add_user("setmgr", &[USER_ROLE_ID], &[Verb::SettingsManage])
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
        public_url.map(str::to_owned),
    );
    let shared = Arc::clone(&settings);
    world.app.state = world
        .app
        .state
        .clone()
        .with_secrets((*store).clone())
        .with_settings(settings)
        .with_email(Arc::clone(&email));
    Rig {
        world,
        email,
        store,
        settings: shared,
        db,
        password: auth_support::password(),
    }
}

async fn call(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut call = Call::new(method, path).ip(78);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

impl Rig {
    async fn admin(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        call(&self.world, Who::Admin, method, path, body).await
    }

    async fn patch(&self, body: Value) -> StatusCode {
        self.admin(Method::PATCH, "/api/v1/settings", Some(body))
            .await
            .0
    }

    /// Save SMTP settings pointing at `fake` with the account `mailer`.
    async fn configure(&self, fake: &FakeSmtp) {
        let status = self
            .patch(json!({
                "smtp.host": "127.0.0.1",
                "smtp.port": fake.port,
                "smtp.tls_mode": "insecure_plain",
                "smtp.username": "mailer",
                "smtp.password": self.password,
                "smtp.from_address": "gameweaver@example.com",
                "smtp.from_name": "Gameweaver",
                "smtp.timeout_secs": 5,
            }))
            .await;
        assert_eq!(status, StatusCode::OK);
    }

    fn behavior(&self) -> Behavior {
        Behavior::with_account("mailer", &self.password)
    }

    async fn status(&self) -> String {
        let (status, body) = self.admin(Method::GET, STATUS, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["status"].as_str().unwrap().to_owned()
    }

    async fn smtp_required(&self) -> bool {
        let (status, body) = self.admin(Method::GET, "/api/v1/session", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["setup"]["smtp_required"].as_bool().unwrap()
    }
}

fn empty(_: &Ctx) -> Value {
    json!({})
}

fn to_someone(_: &Ctx) -> Value {
    json!({ "to": "someone@example.com" })
}

fn route_cases() -> Vec<Case> {
    use Relation::Own;
    use Who::{Admin, Anonymous, Named, Unrelated};
    let (ok, unauth, forbidden, hidden) = (
        StatusCode::OK,
        StatusCode::UNAUTHORIZED,
        StatusCode::FORBIDDEN,
        StatusCode::NOT_FOUND,
    );
    let mut rows = Vec::new();
    for (method, route, body) in [
        (Method::GET, STATUS, None),
        (Method::GET, OUTBOX, None),
        (Method::POST, VALIDATE, Some(empty as fn(&Ctx) -> Value)),
        (Method::POST, TEST, Some(to_someone as fn(&Ctx) -> Value)),
    ] {
        let with = |row: Case| match body {
            Some(body) => row.with_body(body),
            None => row,
        };
        rows.push(with(case(method.clone(), route, Anonymous, Own, unauth)));
        rows.push(with(case(method.clone(), route, Unrelated, Own, forbidden)));
        // Holding the verb is not enough: the tools open outbound connections.
        rows.push(with(case(
            method.clone(),
            route,
            Named("setmgr"),
            Own,
            forbidden,
        )));
        rows.push(with(case(method.clone(), route, Admin, Own, ok)));
    }
    rows.push(case(Method::GET, UNKNOWN, Admin, Own, hidden));
    rows.push(case(Method::GET, UNKNOWN, Unrelated, Own, hidden));
    rows
}

#[tokio::test(flavor = "multi_thread")]
async fn smtp_routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        authz_cases(&rig.world, &route_cases()).await;
    })
    .await;
}

fn last_stage(body: &Value) -> (String, String, String) {
    let last = body["stages"].as_array().unwrap().last().unwrap();
    (
        last["stage"].as_str().unwrap().to_owned(),
        last["outcome"].as_str().unwrap().to_owned(),
        last["message"].as_str().unwrap().to_owned(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn validate_reports_each_stage_and_never_sends() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let fake = FakeSmtp::start(rig.behavior()).await;
        rig.configure(&fake).await;
        assert_eq!(rig.status().await, "configured");

        let (status, body) = rig.admin(Method::POST, VALIDATE, Some(json!({}))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["ok"], true, "{body}");
        let stages: Vec<_> = body["stages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| (s["stage"].as_str().unwrap(), s["outcome"].as_str().unwrap()))
            .collect();
        assert_eq!(
            stages,
            [
                ("config", "ok"),
                ("dns", "ok"),
                ("connect", "ok"),
                ("tls", "skipped"),
                ("auth", "ok")
            ]
        );
        assert_eq!(body["status"], "validated");
        assert_eq!(rig.status().await, "validated");
        assert!(fake.messages().is_empty(), "the check must not send mail");

        // A wrong password fails at the auth stage and still sends nothing.
        let (_, body) = rig
            .admin(
                Method::POST,
                VALIDATE,
                Some(json!({ "password": "wrong-password" })),
            )
            .await;
        assert_eq!(body["ok"], false, "{body}");
        let (stage, outcome, message) = last_stage(&body);
        assert_eq!((stage.as_str(), outcome.as_str()), ("auth", "failed"));
        assert!(message.contains("535"), "{message}");
        assert!(!message.contains("wrong-password"));
        assert!(fake.messages().is_empty());
        // Values that are not the saved ones never change the saved status.
        assert_eq!(rig.status().await, "validated");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn starttls_is_required_when_the_server_does_not_offer_it() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let fake = FakeSmtp::start(Behavior::open()).await;
        let (_, body) = rig
            .admin(
                Method::POST,
                VALIDATE,
                Some(json!({
                    "host": "127.0.0.1",
                    "port": fake.port,
                    "tls_mode": "starttls",
                    "from_address": "gameweaver@example.com",
                })),
            )
            .await;
        assert_eq!(body["ok"], false, "{body}");
        let (stage, outcome, message) = last_stage(&body);
        assert_eq!((stage.as_str(), outcome.as_str()), ("tls", "failed"));
        assert!(message.contains("STARTTLS"), "{message}");
        assert!(fake.messages().is_empty());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_untrusted_certificate_fails_the_tls_stage() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let mut behavior = Behavior::open();
        behavior.tls = true;
        let fake = FakeSmtp::start(behavior).await;
        let (_, body) = rig
            .admin(
                Method::POST,
                VALIDATE,
                Some(json!({
                    "host": "127.0.0.1",
                    "port": fake.port,
                    "tls_mode": "implicit",
                    "from_address": "gameweaver@example.com",
                })),
            )
            .await;
        assert_eq!(body["ok"], false, "{body}");
        let (stage, outcome, message) = last_stage(&body);
        assert_eq!((stage.as_str(), outcome.as_str()), ("tls", "failed"));
        assert!(message.contains("certificate"), "{message}");
        assert!(fake.messages().is_empty());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn connection_failures_do_not_reveal_why() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        // A port nobody listens on, and a name that cannot resolve.
        let closed = {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            listener.local_addr().unwrap().port()
        };
        let (_, body) = rig
            .admin(
                Method::POST,
                VALIDATE,
                Some(json!({
                    "host": "127.0.0.1",
                    "port": closed,
                    "tls_mode": "insecure_plain",
                    "from_address": "gameweaver@example.com",
                    "timeout_secs": 2,
                })),
            )
            .await;
        let (stage, outcome, message) = last_stage(&body);
        assert_eq!((stage.as_str(), outcome.as_str()), ("connect", "failed"));
        assert_eq!(message, "could not connect to the server on that port");
        let (_, body) = rig
            .admin(
                Method::POST,
                VALIDATE,
                Some(json!({
                    "host": "no-such-host.invalid",
                    "tls_mode": "insecure_plain",
                    "from_address": "gameweaver@example.com",
                    "timeout_secs": 3,
                })),
            )
            .await;
        let (stage, outcome, _) = last_stage(&body);
        assert_eq!((stage.as_str(), outcome.as_str()), ("dns", "failed"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_stored_password_is_only_reused_for_the_saved_server() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let fake = FakeSmtp::start(rig.behavior()).await;
        rig.configure(&fake).await;
        let other = FakeSmtp::start(rig.behavior()).await;
        let (_, body) = rig
            .admin(Method::POST, VALIDATE, Some(json!({ "port": other.port })))
            .await;
        assert_eq!(body["ok"], false, "{body}");
        let (stage, _, message) = last_stage(&body);
        assert_eq!(stage, "config");
        assert!(message.contains("password"), "{message}");
        assert_eq!(
            other.auth_attempts(),
            0,
            "the stored password must not be sent elsewhere"
        );
        assert_eq!(other.connections(), 0);

        // Giving the password again for the other server works.
        let (_, body) = rig
            .admin(
                Method::POST,
                VALIDATE,
                Some(json!({ "port": other.port, "password": rig.password })),
            )
            .await;
        assert_eq!(body["ok"], true, "{body}");
        // The saved settings are not validated by a check of other values.
        assert_ne!(rig.status().await, "validated");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_send_delivers_verifies_and_a_setting_change_resets_the_status() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let fake = FakeSmtp::start(rig.behavior()).await;
        assert_eq!(rig.status().await, "unconfigured");
        assert!(rig.smtp_required().await);
        rig.configure(&fake).await;
        assert!(rig.smtp_required().await);

        let (status, body) = rig
            .admin(
                Method::POST,
                TEST,
                Some(json!({ "to": "dest@example.com" })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["ok"], true, "{body}");
        assert!(
            body["server_response"].as_str().unwrap().starts_with("250"),
            "{body}"
        );
        assert_eq!(body["status"], "verified");
        let messages = fake.messages();
        assert_eq!(messages.len(), 1);
        assert!(
            messages[0].to[0].contains("dest@example.com"),
            "{:?}",
            messages[0]
        );
        assert!(messages[0].data.contains("Subject: Gameweaver test email"));
        assert!(rig.email.is_ready().await);
        assert!(!rig.smtp_required().await);

        // Changing a setting drops the status back to configured.
        assert_eq!(
            rig.patch(json!({ "smtp.host": "localhost" })).await,
            StatusCode::OK
        );
        assert_eq!(rig.status().await, "configured");
        assert!(!rig.email.is_ready().await);
        assert!(rig.smtp_required().await);

        // So does a changed sender name.
        rig.configure(&fake).await;
        let (_, body) = rig
            .admin(
                Method::POST,
                TEST,
                Some(json!({ "to": "dest@example.com" })),
            )
            .await;
        assert_eq!(body["status"], "verified", "{body}");
        assert_eq!(
            rig.patch(json!({ "smtp.from_name": "Other" })).await,
            StatusCode::OK
        );
        assert_eq!(rig.status().await, "configured");

        // The audit trail names the target address.
        let events = rig.world.app.audit.events();
        let sends: Vec<_> = events
            .iter()
            .filter(|e| e.action == "smtp.test_send")
            .collect();
        assert_eq!(sends.len(), 2);
        assert!(format!("{sends:?}").contains("dest@example.com"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_test_send_reports_the_server_line_and_does_not_verify() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let mut behavior = rig.behavior();
        behavior.refuse_recipients = true;
        let fake = FakeSmtp::start(behavior).await;
        rig.configure(&fake).await;
        let (_, body) = rig
            .admin(
                Method::POST,
                TEST,
                Some(json!({ "to": "dest@example.com" })),
            )
            .await;
        assert_eq!(body["ok"], false, "{body}");
        assert!(body["message"].as_str().unwrap().contains("550"), "{body}");
        assert_eq!(body["status"], "configured");
        let (status, _) = rig
            .admin(Method::POST, TEST, Some(json!({ "to": "not an address" })))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_checks_are_rate_limited_per_admin() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        for n in 1..=6 {
            let (status, _) = rig
                .admin(
                    Method::POST,
                    TEST,
                    Some(json!({ "to": "dest@example.com" })),
                )
                .await;
            let expected = if n <= 5 {
                StatusCode::OK
            } else {
                StatusCode::TOO_MANY_REQUESTS
            };
            assert_eq!(status, expected, "test send {n}");
        }
        for n in 1..=11 {
            let (status, _) = rig.admin(Method::POST, VALIDATE, Some(json!({}))).await;
            let expected = if n <= 10 {
                StatusCode::OK
            } else {
                StatusCode::TOO_MANY_REQUESTS
            };
            assert_eq!(status, expected, "validate {n}");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_password_is_never_returned_or_audited() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let fake = FakeSmtp::start(rig.behavior()).await;
        rig.configure(&fake).await;
        let mut seen = Vec::new();
        for (method, path, body) in [
            (Method::GET, "/api/v1/settings", None),
            (Method::GET, STATUS, None),
            (Method::GET, OUTBOX, None),
            (Method::POST, VALIDATE, Some(json!({}))),
            (
                Method::POST,
                TEST,
                Some(json!({ "to": "dest@example.com" })),
            ),
        ] {
            seen.push(rig.admin(method, path, body).await.1);
        }
        let entry = seen[0]["groups"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|g| g["settings"].as_array().unwrap())
            .find(|s| s["key"] == "smtp.password")
            .unwrap();
        assert_eq!(entry["value"], "********");
        assert_eq!(entry["sensitive"], true);
        for body in &seen {
            assert!(
                !body.to_string().contains(&rig.password),
                "a response leaked the password"
            );
        }
        let audit = format!("{:?}", rig.world.app.audit.events());
        assert!(
            !audit.contains(&rig.password),
            "the audit trail holds the password"
        );
        assert!(audit.contains("smtp.password"));
    })
    .await;
}

fn unwrap_qp(text: &str) -> String {
    text.replace("=\r\n", "").replace("=3D", "=")
}

fn at(offset_secs: i64) -> OffsetDateTime {
    OffsetDateTime::now_utc() + time::Duration::seconds(offset_secs)
}

async fn queue_reset(email: &EmailService, to: &str, token: &str) -> String {
    email
        .enqueue(
            Outgoing::new(Template::PasswordReset, to)
                .var("name", "Eve")
                .secret("token", token),
        )
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn queued_mail_is_sent_with_the_token_rendered_at_send_time_and_then_cleared() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let fake = FakeSmtp::start(rig.behavior()).await;
        rig.configure(&fake).await;
        let token = auth_support::password();
        let id = queue_reset(&rig.email, "user@example.com", &token).await;

        let queued = rig.email.outbox(Some("queued"), 10).await.unwrap();
        assert_eq!(queued.len(), 1);
        assert!(
            !queued[0].payload_json.contains(&token),
            "the token must stay sealed"
        );
        let secret_id = queued[0].secret_id.clone().expect("a sealed token");

        let report = rig
            .email
            .process_due(at(1), &OutboxOptions::default(), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!((report.sent, report.retried, report.failed), (1, 0, 0));
        let sent = &fake.messages()[0];
        assert!(sent.to[0].contains("user@example.com"));
        assert!(
            unwrap_qp(&sent.data).contains(&format!("{PUBLIC_URL}/reset-password#token={token}")),
            "{}",
            sent.data
        );

        let rows = rig.email.outbox(Some("sent"), 10).await.unwrap();
        assert_eq!(rows[0].id, id);
        assert_eq!(rows[0].attempts, 1);
        assert!(rows[0].secret_id.is_none());
        assert!(!rows[0].payload_json.contains(&token));
        assert!(
            SqlSecretRepo::new(rig.db.clone())
                .get(&secret_id)
                .await
                .is_err(),
            "the sealed token must be deleted once sent"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_server_is_retried_with_backoff_and_then_marked_failed() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let mut behavior = rig.behavior();
        behavior.unavailable = true;
        let fake = FakeSmtp::start(behavior).await;
        rig.configure(&fake).await;
        let token = auth_support::password();
        queue_reset(&rig.email, "user@example.com", &token).await;
        let secret_id = rig.email.outbox(None, 1).await.unwrap()[0]
            .secret_id
            .clone()
            .unwrap();

        let options = OutboxOptions::default();
        let cancel = CancellationToken::new();
        let mut moment = 1;
        let mut waits = Vec::new();
        for attempt in 1..=5_i64 {
            let report = rig
                .email
                .process_due(at(moment), &options, &cancel)
                .await
                .unwrap();
            let row = rig.email.outbox(None, 1).await.unwrap().remove(0);
            assert_eq!(row.attempts, attempt, "attempt {attempt}");
            if attempt < 5 {
                assert_eq!((report.retried, report.failed), (1, 0), "attempt {attempt}");
                assert_eq!(row.status, "queued");
                assert!(
                    row.last_error.as_deref().unwrap().contains("421"),
                    "{row:?}"
                );
                let delay = i64::try_from(options.backoff(attempt).as_secs()).unwrap();
                waits.push(delay);
                // Not due before the delay has passed.
                let early = rig
                    .email
                    .process_due(at(moment + delay - 30), &options, &cancel)
                    .await
                    .unwrap();
                assert_eq!((early.sent, early.retried, early.failed), (0, 0, 0));
                moment += delay + 1;
            } else {
                assert_eq!(report.failed, 1);
                assert_eq!(row.status, "failed");
                assert!(row.secret_id.is_none());
            }
        }
        assert_eq!(waits, [60, 120, 240, 480]);
        assert_eq!(fake.connections(), 5);
        assert!(
            SqlSecretRepo::new(rig.db.clone())
                .get(&secret_id)
                .await
                .is_err()
        );

        // Administrators see the failed message and why, never the token.
        let (status, body) = rig
            .admin(Method::GET, &format!("{OUTBOX}?status=failed"), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let entries = body.as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["status"], "failed");
        assert_eq!(entries[0]["attempts"], 5);
        assert_eq!(entries[0]["to"], "user@example.com");
        assert!(entries[0]["last_error"].as_str().unwrap().contains("421"));
        assert!(!body.to_string().contains(&token));
        let (_, counts) = rig.admin(Method::GET, STATUS, None).await;
        assert_eq!(counts["outbox"]["failed"], 1);
        let (status, _) = rig
            .admin(Method::GET, &format!("{OUTBOX}?status=bogus"), None)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // Once the server recovers, new mail goes through at the first attempt.
        fake.set_behavior(rig.behavior());
        queue_reset(&rig.email, "second@example.com", &token).await;
        let report = rig
            .email
            .process_due(at(3000), &options, &cancel)
            .await
            .unwrap();
        assert_eq!(report.sent, 1);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_that_retrying_cannot_change_fails_at_once() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let mut behavior = rig.behavior();
        behavior.refuse_recipients = true;
        let fake = FakeSmtp::start(behavior).await;
        rig.configure(&fake).await;
        queue_reset(&rig.email, "nobody@example.com", "tok").await;
        let report = rig
            .email
            .process_due(at(1), &OutboxOptions::default(), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(report.failed, 1);
        let row = rig.email.outbox(None, 1).await.unwrap().remove(0);
        assert_eq!((row.status.as_str(), row.attempts), ("failed", 1));
        assert!(row.last_error.unwrap().contains("550"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mail_waits_while_smtp_is_unconfigured_and_the_rate_limit_is_kept() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let options = OutboxOptions::default();
        let cancel = CancellationToken::new();
        queue_reset(&rig.email, "a@example.com", "t1").await;
        queue_reset(&rig.email, "b@example.com", "t2").await;
        let report = rig
            .email
            .process_due(at(1), &options, &cancel)
            .await
            .unwrap();
        assert_eq!((report.sent, report.retried, report.failed), (0, 0, 0));
        assert_eq!(rig.email.outbox(Some("queued"), 10).await.unwrap().len(), 2);
        assert!(
            rig.email
                .outbox(None, 10)
                .await
                .unwrap()
                .iter()
                .all(|r| r.attempts == 0)
        );

        let fake = FakeSmtp::start(rig.behavior()).await;
        rig.configure(&fake).await;
        assert_eq!(
            rig.patch(json!({ "smtp.max_per_minute": 1 })).await,
            StatusCode::OK
        );
        let first = rig
            .email
            .process_due(at(1), &options, &cancel)
            .await
            .unwrap();
        assert_eq!(first.sent, 1);
        let held = rig
            .email
            .process_due(at(2), &options, &cancel)
            .await
            .unwrap();
        assert_eq!(
            held.sent, 0,
            "the per-minute limit holds the second message"
        );
        let later = rig
            .email
            .process_due(at(90), &options, &cancel)
            .await
            .unwrap();
        assert_eq!(later.sent, 1);
        assert_eq!(fake.messages().len(), 2);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_worker_sends_on_a_wake_and_stops_on_shutdown() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let fake = FakeSmtp::start(rig.behavior()).await;
        rig.configure(&fake).await;
        let cancel = CancellationToken::new();
        let options = OutboxOptions {
            poll: Duration::from_millis(50),
            ..OutboxOptions::default()
        };
        let worker = EmailWorker::spawn(Arc::clone(&rig.email), options, cancel.clone());
        queue_reset(&rig.email, "live@example.com", "tok").await;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while fake.messages().is_empty() && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(
            fake.messages().len(),
            1,
            "the worker did not send the message"
        );
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(5), worker.join())
            .await
            .expect("the worker stops on shutdown");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn enqueue_rejects_bad_input() {
    with_each_backend(|db, _| async move {
        let rig = rig(db.clone()).await;
        let email = &rig.email;
        let bad_address = email
            .enqueue(Outgoing::new(Template::Test, "not an address"))
            .await;
        assert!(matches!(bad_address, Err(EmailError::InvalidAddress)));
        // A token is never a public variable.
        let public_token = email
            .enqueue(
                Outgoing::new(Template::PasswordReset, "a@example.com")
                    .var("name", "Eve")
                    .var("token", "tok")
                    .secret("token", "tok"),
            )
            .await;
        assert!(matches!(
            public_token,
            Err(EmailError::Template(TemplateError::UnexpectedVar(_)))
        ));
        let missing = email
            .enqueue(Outgoing::new(Template::PasswordReset, "a@example.com").var("name", "Eve"))
            .await;
        assert!(matches!(
            missing,
            Err(EmailError::Template(TemplateError::MissingVar("token")))
        ));

        // Links need a public URL.
        let bare = EmailService::new(db, Arc::clone(&rig.store), Arc::clone(&rig.settings), None);
        let no_url = bare
            .enqueue(
                Outgoing::new(Template::VerifyEmail, "a@example.com")
                    .var("name", "Eve")
                    .secret("token", "tok"),
            )
            .await;
        assert!(matches!(
            no_url,
            Err(EmailError::Template(TemplateError::NoPublicUrl))
        ));
        assert!(
            bare.enqueue(Outgoing::new(Template::Test, "a@example.com"))
                .await
                .is_ok()
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_status_is_unconfigured_until_a_host_and_sender_exist() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        assert_eq!(rig.email.status().await.unwrap(), SmtpStatus::Unconfigured);
        assert_eq!(
            rig.patch(json!({ "smtp.host": "smtp.example.com" })).await,
            StatusCode::OK
        );
        assert_eq!(rig.email.status().await.unwrap(), SmtpStatus::Unconfigured);
        assert_eq!(
            rig.patch(json!({ "smtp.from_address": "gw@example.com" }))
                .await,
            StatusCode::OK
        );
        assert_eq!(rig.email.status().await.unwrap(), SmtpStatus::Configured);
        // Bad values are refused by the settings validation.
        assert_eq!(
            rig.patch(json!({ "smtp.tls_mode": "ssl" })).await,
            StatusCode::BAD_REQUEST
        );
    })
    .await;
}

/// Give the Admin a confirmed authenticator, so step-up applies to their sessions.
async fn enroll_admin_mfa(rig: &Rig) {
    use gw_db::repo::mfa::{MfaRepo, MfaRow, SqlMfaRepo};
    use gw_db::repo::secrets::SecretRow;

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
    let at = "2026-01-01T00:00:00.000Z";
    let row = MfaRow {
        user_id: rig.world.admin.0.id.clone(),
        totp_secret_id: sealed.id,
        enabled_at: None,
        last_used_step: None,
        created_at: at.into(),
    };
    let (repo, user) = (SqlMfaRepo::new(rig.db.clone()), row.user_id.clone());
    rig.db
        .tx(move |tx| {
            Box::pin(async move {
                repo.insert_in(tx, &row).await?;
                repo.enable_in(tx, &user, at, 1).await
            })
        })
        .await
        .unwrap();
}

/// A session of the Admin that passed the second factor `minutes_ago` minutes ago.
async fn mfa_cookie(rig: &Rig, minutes_ago: i64) -> String {
    let cookie = rig.world.session_for(Who::Admin).await.unwrap();
    let at =
        gw_server::auth::timestamp(gw_server::auth::now() - time::Duration::minutes(minutes_ago));
    let sql = "UPDATE sessions SET mfa_satisfied = $1, mfa_verified_at = $2 WHERE user_id = $3";
    let user = &rig.world.admin.0.id;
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
    cookie
}

async fn patch_with(rig: &Rig, cookie: &str, body: Value) -> (StatusCode, Value) {
    let request = Call::new(Method::PATCH, "/api/v1/settings")
        .ip(78)
        .cookie(cookie)
        .json(body)
        .build();
    let reply = rig.world.app.send(request).await;
    (reply.status, reply.body)
}

#[tokio::test(flavor = "multi_thread")]
async fn smtp_changes_need_a_fresh_second_factor_while_the_secrets_toggle_is_on() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        enroll_admin_mfa(&rig).await;
        let stale = mfa_cookie(&rig, 30).await;
        for body in [
            json!({ "smtp.host": "smtp.example.com" }),
            json!({ "smtp.password": "<password>" }),
        ] {
            let (status, reply) = patch_with(&rig, &stale, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
            assert_eq!(reply["code"], "mfa_stepup_required", "{reply}");
        }
        // Nothing was written.
        assert_eq!(rig.email.config().unwrap().host, "");
        assert_eq!(rig.email.status().await.unwrap(), SmtpStatus::Unconfigured);

        // A recent second factor lets the change through.
        let fresh = mfa_cookie(&rig, 1).await;
        let (status, reply) =
            patch_with(&rig, &fresh, json!({ "smtp.host": "smtp.example.com" })).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(rig.email.config().unwrap().host, "smtp.example.com");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn smtp_changes_are_not_asked_for_a_second_factor_when_the_toggle_is_off() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        assert_eq!(
            rig.patch(json!({ "auth.stepup.secrets": false })).await,
            StatusCode::OK
        );
        enroll_admin_mfa(&rig).await;
        let stale = mfa_cookie(&rig, 30).await;
        let (status, reply) =
            patch_with(&rig, &stale, json!({ "smtp.host": "smtp.example.com" })).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(rig.email.config().unwrap().host, "smtp.example.com");
    })
    .await;
}

/// What a send reports when the connection dies during an implicit TLS handshake: the same
/// fixed text as any other connection failure.
const TLS_FAILED: &str = "the server could not be reached or closed the connection";

impl Rig {
    /// Save settings that reach `fake` over implicit TLS.
    async fn configure_tls(&self, fake: &FakeSmtp) {
        self.configure(fake).await;
        assert_eq!(
            self.patch(json!({ "smtp.tls_mode": "implicit" })).await,
            StatusCode::OK
        );
    }

    async fn test_send(&self) -> Value {
        let (status, body) = self
            .admin(
                Method::POST,
                TEST,
                Some(json!({ "to": "dest@example.com" })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }
}

fn tls_behavior(rig: &Rig) -> Behavior {
    let mut behavior = rig.behavior();
    behavior.tls = true;
    behavior
}

#[tokio::test(flavor = "multi_thread")]
async fn a_private_ca_relay_is_refused_until_its_ca_is_pasted_or_all_certificates_are_trusted() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let fake = FakeSmtp::start(tls_behavior(&rig)).await;
        rig.configure_tls(&fake).await;

        // Neither setting: the certificate is not trusted and nothing is delivered.
        let body = rig.test_send().await;
        assert_eq!(body["ok"], false, "{body}");
        assert_eq!(body["message"], TLS_FAILED, "{body}");
        assert!(fake.messages().is_empty());
        let (_, body) = rig.admin(Method::POST, VALIDATE, Some(json!({}))).await;
        assert_eq!(body["ok"], false, "{body}");
        assert_eq!(body["certificate_verification_off"], false, "{body}");

        // The relay's CA certificate makes it trusted.
        assert_eq!(
            rig.patch(json!({ "smtp.ca_certificate": fake.ca_pem }))
                .await,
            StatusCode::OK
        );
        assert_eq!(rig.status().await, "configured");
        let (_, body) = rig.admin(Method::POST, VALIDATE, Some(json!({}))).await;
        assert_eq!(body["ok"], true, "{body}");
        assert_eq!(body["certificate_verification_off"], false, "{body}");
        let body = rig.test_send().await;
        assert_eq!(body["ok"], true, "{body}");
        assert_eq!(body["status"], "verified");
        assert_eq!(fake.messages().len(), 1);

        // Removing it resets the status and the relay is refused again.
        assert_eq!(
            rig.patch(json!({ "smtp.ca_certificate": "" })).await,
            StatusCode::OK
        );
        assert_eq!(rig.status().await, "configured");
        let body = rig.test_send().await;
        assert_eq!(body["message"], TLS_FAILED, "{body}");

        // Trusting all certificates sends, and says so.
        assert_eq!(
            rig.patch(json!({ "smtp.trust_all_certificates": true }))
                .await,
            StatusCode::OK
        );
        let (_, body) = rig.admin(Method::GET, STATUS, None).await;
        assert_eq!(body["certificate_verification_off"], true, "{body}");
        let (_, body) = rig.admin(Method::POST, VALIDATE, Some(json!({}))).await;
        assert_eq!(body["ok"], true, "{body}");
        assert_eq!(body["certificate_verification_off"], true, "{body}");
        let tls = body["stages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["stage"] == "tls")
            .unwrap();
        assert!(
            tls["message"].as_str().unwrap().contains("not verified"),
            "{tls}"
        );
        let body = rig.test_send().await;
        assert_eq!(body["ok"], true, "{body}");
        assert_eq!(body["status"], "verified");
        assert_eq!(fake.messages().len(), 2);

        // Turning it off again resets "verified".
        assert_eq!(
            rig.patch(json!({ "smtp.trust_all_certificates": false }))
                .await,
            StatusCode::OK
        );
        assert_eq!(rig.status().await, "configured");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unsaved_certificate_values_are_used_by_validate_without_being_saved() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let fake = FakeSmtp::start(tls_behavior(&rig)).await;
        rig.configure_tls(&fake).await;

        let (_, body) = rig
            .admin(
                Method::POST,
                VALIDATE,
                Some(json!({ "ca_certificate": fake.ca_pem })),
            )
            .await;
        assert_eq!(body["ok"], true, "{body}");
        assert_eq!(body["certificate_verification_off"], false, "{body}");
        // The checked values differ from the saved ones, so nothing counts as validated.
        assert_eq!(body["status"], "configured", "{body}");
        assert_eq!(rig.email.config().unwrap().ca_certificate, "");

        let (_, body) = rig
            .admin(
                Method::POST,
                VALIDATE,
                Some(json!({ "trust_all_certificates": true })),
            )
            .await;
        assert_eq!(body["ok"], true, "{body}");
        assert_eq!(body["certificate_verification_off"], true, "{body}");
        assert!(!rig.email.config().unwrap().trust_all_certificates);

        let (status, body) = rig
            .admin(
                Method::POST,
                VALIDATE,
                Some(json!({ "ca_certificate": "not a certificate" })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["ok"], false, "{body}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn trusting_all_certificates_does_not_apply_without_tls() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let fake = FakeSmtp::start(rig.behavior()).await;
        rig.configure(&fake).await;
        assert_eq!(
            rig.patch(json!({ "smtp.trust_all_certificates": true }))
                .await,
            StatusCode::OK
        );
        let (_, body) = rig.admin(Method::GET, STATUS, None).await;
        assert_eq!(body["certificate_verification_off"], false, "{body}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invalid_ca_certificate_is_refused_on_save() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let fake = FakeSmtp::start(tls_behavior(&rig)).await;
        let key = rcgen::KeyPair::generate().unwrap().serialize_pem();
        let bad = [
            "not a certificate".to_owned(),
            "-----BEGIN CERTIFICATE-----\n!!!\n-----END CERTIFICATE-----\n".to_owned(),
            "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n".to_owned(),
            key.clone(),
            format!("{}\n{key}", fake.ca_pem),
            fake.ca_pem.replace("CERTIFICATE", "TRUSTED CERTIFICATE"),
            format!("{}{}", fake.ca_pem, "x".repeat(64 * 1024)),
        ];
        for value in bad {
            let (status, body) = rig
                .admin(
                    Method::PATCH,
                    "/api/v1/settings",
                    Some(json!({ "smtp.ca_certificate": value })),
                )
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(body["code"], "validation", "{body}");
        }
        // Nothing was stored.
        assert_eq!(rig.email.config().unwrap().ca_certificate, "");
        // Several certificates are fine, and so is clearing the value.
        let two = format!("{}{}", fake.ca_pem, fake.ca_pem);
        assert_eq!(
            rig.patch(json!({ "smtp.ca_certificate": two })).await,
            StatusCode::OK
        );
        assert_eq!(
            rig.patch(json!({ "smtp.ca_certificate": "" })).await,
            StatusCode::OK
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn certificate_trust_changes_need_a_fresh_second_factor() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let fake = FakeSmtp::start(tls_behavior(&rig)).await;
        enroll_admin_mfa(&rig).await;
        let stale = mfa_cookie(&rig, 30).await;
        for body in [
            json!({ "smtp.ca_certificate": fake.ca_pem }),
            json!({ "smtp.trust_all_certificates": true }),
        ] {
            let (status, reply) = patch_with(&rig, &stale, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
            assert_eq!(reply["code"], "mfa_stepup_required", "{reply}");
        }
        let config = rig.email.config().unwrap();
        assert!(config.ca_certificate.is_empty() && !config.trust_all_certificates);

        let fresh = mfa_cookie(&rig, 1).await;
        let (status, reply) = patch_with(
            &rig,
            &fresh,
            json!({ "smtp.ca_certificate": fake.ca_pem, "smtp.trust_all_certificates": true }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert!(rig.email.config().unwrap().trust_all_certificates);
    })
    .await;
}
