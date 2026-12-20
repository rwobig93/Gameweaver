//! Notification channels: the admin API, signed webhook delivery through the outbound
//! guard, retries and rate limits, the email channel and the caller's subscriptions.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use auth_support::Call;
use authz::{Case, Ctx, Relation, Who, World, authz_cases, case};
use aws_lc_rs::hmac;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::routing::post;
use gw_db::Db;
use gw_db::repo::roles::USER_ROLE_ID;
use gw_db::repo::secrets::SqlSecretRepo;
use gw_db::repo::users::{SqlUserRepo, UserRepo};
use gw_protocol::browser::NotificationLevel;
use gw_server::auth::{now, timestamp};
use gw_server::crypto::{self, KekLocator, SecretStore};
use gw_server::email::EmailService;
use gw_server::notifications::delivery::{DeliveryOptions, DeliveryService, ProcessReport};
use gw_server::notifications::event::{EventKind, NotifyEvent};
use gw_server::rbac::catalog::Verb;
use gw_server::settings::{Settings, SettingsRegistry};
use harness::with_each_backend;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

const PUBLIC_URL: &str = "https://gw.test";
const CHANNELS: &str = "/api/v1/admin/notification-channels";
const PREFS: &str = "/api/v1/me/notification-preferences";
const SIGNING_SECRET: &str = "0123456789abcdef-signing";

type Hits = Arc<Mutex<Vec<(HeaderMap, Vec<u8>)>>>;

/// A local destination that records requests and answers with a settable status.
struct Hook {
    addr: SocketAddr,
    hits: Hits,
    status: Arc<AtomicU16>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Hook {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone)]
struct HookState {
    hits: Hits,
    status: Arc<AtomicU16>,
}

async fn record(State(state): State<HookState>, headers: HeaderMap, body: Bytes) -> StatusCode {
    state.hits.lock().unwrap().push((headers, body.to_vec()));
    StatusCode::from_u16(state.status.load(Ordering::SeqCst)).unwrap()
}

impl Hook {
    async fn start(status: u16) -> Self {
        let state = HookState {
            hits: Hits::default(),
            status: Arc::new(AtomicU16::new(status)),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/hook", post(record))
            .with_state(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            addr,
            hits: state.hits,
            status: state.status,
            task,
        }
    }

    fn url(&self) -> String {
        format!("http://{}/hook", self.addr)
    }

    fn count(&self) -> usize {
        self.hits.lock().unwrap().len()
    }
}

struct Rig {
    world: World,
    email: Arc<EmailService>,
    store: Arc<SecretStore>,
    settings: Arc<Settings>,
    db: Db,
}

async fn rig(db: Db) -> Rig {
    let mut world = World::new(db.clone()).await;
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
        Some(PUBLIC_URL.to_owned()),
    );
    world.app.state = world
        .app
        .state
        .clone()
        .with_secrets((*store).clone())
        .with_settings(Arc::clone(&settings))
        .with_email(Arc::clone(&email));
    Rig {
        world,
        email,
        store,
        settings,
        db,
    }
}

async fn call(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut call = Call::new(method, path).ip(79);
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

    async fn allow_loopback(&self) {
        let (status, body) = self
            .admin(
                Method::PATCH,
                "/api/v1/settings",
                Some(json!({ "net.allowed_private_hosts": ["127.0.0.1"] })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    async fn create(&self, hook: &Hook, name: &str, events: &[&str]) -> Value {
        let (status, body) = self
            .admin(
                Method::POST,
                CHANNELS,
                Some(json!({
                    "kind": "webhook",
                    "name": name,
                    "url": hook.url(),
                    "secret": SIGNING_SECRET,
                    "events": events,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body
    }

    fn delivery(&self, options: &DeliveryOptions) -> Arc<DeliveryService> {
        DeliveryService::new(
            self.db.clone(),
            Arc::clone(&self.store),
            Arc::clone(&self.world.app.state.oidc),
            Some(Arc::clone(&self.settings)),
            Some(PUBLIC_URL.to_owned()),
            options,
        )
    }

    fn admin_id(&self) -> String {
        self.world.admin.0.id.clone()
    }

    async fn channel(&self, id: &str) -> Value {
        let (status, body) = self.admin(Method::GET, CHANNELS, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body.as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == id)
            .cloned()
            .unwrap()
    }
}

fn event(kind: EventKind) -> NotifyEvent {
    NotifyEvent {
        kind,
        level: NotificationLevel::Error,
        title: "Backup failed".into(),
        body: "The nightly backup of Survival failed".into(),
        link: Some("/servers/abc".into()),
    }
}

fn new_webhook(ctx: &Ctx) -> Value {
    json!({
        "kind": "webhook",
        "name": format!("hook-{}", ctx.unique),
        "url": "https://example.com/hook",
        "secret": SIGNING_SECRET,
        "events": ["backup_failed"],
    })
}

fn patch_name(_: &Ctx) -> Value {
    json!({ "name": "renamed" })
}

fn put_none(_: &Ctx) -> Value {
    json!({ "email": [] })
}

fn route_cases() -> Vec<Case> {
    use Relation::Own;
    use Who::{Admin, Anonymous, Named, Unrelated};
    let (ok, created, unauth, forbidden, hidden) = (
        StatusCode::OK,
        StatusCode::CREATED,
        StatusCode::UNAUTHORIZED,
        StatusCode::FORBIDDEN,
        StatusCode::NOT_FOUND,
    );
    let missing = "/api/v1/admin/notification-channels/missing";
    let missing_test = "/api/v1/admin/notification-channels/missing/test";
    let mut rows = Vec::new();
    // The verb alone opens every admin route; an id that does not exist is a 404 behind it.
    for (method, route, body, allowed) in [
        (Method::GET, CHANNELS, None, ok),
        (
            Method::POST,
            CHANNELS,
            Some(new_webhook as fn(&Ctx) -> Value),
            created,
        ),
        (
            Method::PATCH,
            missing,
            Some(patch_name as fn(&Ctx) -> Value),
            hidden,
        ),
        (Method::DELETE, missing, None, hidden),
        (Method::POST, missing_test, None, hidden),
    ] {
        let with = |row: Case| match body {
            Some(body) => row.with_body(body),
            None => row,
        };
        rows.push(with(case(method.clone(), route, Anonymous, Own, unauth)));
        rows.push(with(case(method.clone(), route, Unrelated, Own, forbidden)));
        rows.push(with(case(
            method.clone(),
            route,
            Named("setmgr"),
            Own,
            allowed,
        )));
        rows.push(with(case(method.clone(), route, Admin, Own, allowed)));
    }
    for (method, body) in [
        (Method::GET, None),
        (Method::PUT, Some(put_none as fn(&Ctx) -> Value)),
    ] {
        let with = |row: Case| match body {
            Some(body) => row.with_body(body),
            None => row,
        };
        rows.push(with(case(method.clone(), PREFS, Anonymous, Own, unauth)));
        rows.push(with(case(method.clone(), PREFS, Unrelated, Own, ok)));
    }
    rows
}

#[tokio::test(flavor = "multi_thread")]
async fn routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        authz_cases(&rig.world, &route_cases()).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn destinations_on_private_addresses_are_refused() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        for url in [
            "https://10.0.0.5/api/webhooks/1/token",
            "https://127.0.0.1/api/webhooks/1/token",
            "https://169.254.169.254/api/webhooks/1/token",
            "http://discord.com/api/webhooks/1/token",
        ] {
            let (status, body) = rig
                .admin(
                    Method::POST,
                    CHANNELS,
                    Some(json!({ "kind": "discord", "name": "d", "url": url, "events": ["host_offline"] })),
                )
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{url}: {body}");
        }
        let (status, _) = rig
            .admin(
                Method::POST,
                CHANNELS,
                Some(json!({ "kind": "webhook", "name": "w", "url": "https://192.168.1.9/h", "secret": SIGNING_SECRET, "events": ["host_offline"] })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, body) = rig
            .admin(
                Method::POST,
                CHANNELS,
                Some(json!({ "kind": "discord", "name": "d", "url": "https://discord.com/api/webhooks/1/token", "events": ["host_offline"] })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body["host"], "discord.com");
        assert!(!body.to_string().contains("token"), "{body}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn webhooks_are_signed_and_the_secret_is_never_returned() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        rig.allow_loopback().await;
        let hook = Hook::start(204).await;
        let created = rig.create(&hook, "ops", &["backup_failed"]).await;
        let text = created.to_string();
        assert!(
            !text.contains(SIGNING_SECRET) && !text.contains("127.0.0.1:"),
            "{text}"
        );
        let id = created["id"].as_str().unwrap();

        let options = DeliveryOptions::default();
        let dispatcher = rig.world.app.state.dispatcher().unwrap();
        let report = dispatcher
            .dispatch(&event(EventKind::BackupFailed), &[rig.admin_id()])
            .await;
        assert_eq!((report.in_app, report.channels), (1, 1));
        // An event type the channel did not choose is not queued.
        let other = dispatcher
            .dispatch(&event(EventKind::HostOffline), &[])
            .await;
        assert_eq!(other.channels, 0);

        let done = rig
            .delivery(&options)
            .process_due(now(), &options, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(done.sent, 1);
        assert_eq!(hook.count(), 1);

        let (headers, body) = hook.hits.lock().unwrap()[0].clone();
        let timestamp = headers["x-gameweaver-timestamp"]
            .to_str()
            .unwrap()
            .to_owned();
        let signature = headers["x-gameweaver-signature"].to_str().unwrap();
        let hex = signature.strip_prefix("sha256=").unwrap();
        let tag: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        let key = hmac::Key::new(hmac::HMAC_SHA256, SIGNING_SECRET.as_bytes());
        let mut message = format!("{timestamp}.").into_bytes();
        message.extend_from_slice(&body);
        hmac::verify(&key, &message, &tag).expect("the signature verifies");
        assert_eq!(headers["x-gameweaver-event"], "backup_failed");
        let payload: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["title"], "Backup failed");
        assert_eq!(payload["url"], "https://gw.test/servers/abc");
        assert!(!String::from_utf8_lossy(&body).contains(SIGNING_SECRET));

        let channel = rig.channel(id).await;
        assert_eq!(channel["status"]["last_status"], "ok");
        assert_eq!(channel["status"]["queued"], 0);

        // The in-app notification is always stored.
        let (status, list) = rig.admin(Method::GET, "/api/v1/notifications", None).await;
        assert_eq!(status, StatusCode::OK);
        let titles: Vec<_> = list["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["title"].as_str().unwrap())
            .collect();
        assert!(titles.contains(&"Backup failed"), "{titles:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn failures_retry_with_backoff_then_give_up() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        rig.allow_loopback().await;
        let hook = Hook::start(503).await;
        let created = rig.create(&hook, "flaky", &["backup_failed"]).await;
        let id = created["id"].as_str().unwrap();
        let options = DeliveryOptions {
            base_backoff: Duration::from_secs(30),
            max_attempts: 3,
            ..DeliveryOptions::default()
        };
        let service = rig.delivery(&options);
        let cancel = CancellationToken::new();
        rig.world
            .app
            .state
            .dispatcher()
            .unwrap()
            .dispatch(&event(EventKind::BackupFailed), &[])
            .await;

        let start = now();
        let first = service.process_due(start, &options, &cancel).await.unwrap();
        assert_eq!((first.retried, first.failed), (1, 0));
        // Not due again before the backoff has passed.
        let early = service
            .process_due(start + time::Duration::seconds(5), &options, &cancel)
            .await
            .unwrap();
        assert_eq!(early, ProcessReport::default());
        let second = service
            .process_due(start + time::Duration::minutes(5), &options, &cancel)
            .await
            .unwrap();
        assert_eq!(second.retried, 1);
        let third = service
            .process_due(start + time::Duration::hours(1), &options, &cancel)
            .await
            .unwrap();
        assert_eq!((third.retried, third.failed), (0, 1));
        assert_eq!(hook.count(), 3);

        let channel = rig.channel(id).await;
        assert_eq!(channel["status"]["last_status"], "failed");
        assert_eq!(channel["status"]["failed"], 1);
        let error = channel["status"]["last_error"].as_str().unwrap();
        assert!(
            error.contains("503") && !error.contains("127.0.0.1"),
            "{error}"
        );

        // A refusal that retrying cannot change fails at once.
        hook.status.store(404, Ordering::SeqCst);
        rig.world
            .app
            .state
            .dispatcher()
            .unwrap()
            .dispatch(&event(EventKind::BackupFailed), &[])
            .await;
        let gone = service
            .process_due(start + time::Duration::hours(2), &options, &cancel)
            .await
            .unwrap();
        assert_eq!((gone.retried, gone.failed), (0, 1));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn each_channel_is_rate_limited_without_losing_deliveries() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        rig.allow_loopback().await;
        let hook = Hook::start(200).await;
        rig.create(&hook, "busy", &["backup_failed"]).await;
        let options = DeliveryOptions {
            rate_limit: 1,
            ..DeliveryOptions::default()
        };
        let dispatcher = rig.world.app.state.dispatcher().unwrap();
        for _ in 0..2 {
            dispatcher
                .dispatch(&event(EventKind::BackupFailed), &[])
                .await;
        }
        let report = rig
            .delivery(&options)
            .process_due(now(), &options, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!((report.sent, report.limited), (1, 1));
        assert_eq!(hook.count(), 1);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn blocked_destinations_fail_at_delivery_too() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        rig.allow_loopback().await;
        let hook = Hook::start(200).await;
        let created = rig.create(&hook, "later", &["backup_failed"]).await;
        // The administrator removes the allowlist entry after the channel was saved.
        let (status, _) = rig
            .admin(
                Method::PATCH,
                "/api/v1/settings",
                Some(json!({ "net.allowed_private_hosts": [] })),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        rig.world
            .app
            .state
            .dispatcher()
            .unwrap()
            .dispatch(&event(EventKind::BackupFailed), &[])
            .await;
        let options = DeliveryOptions::default();
        let report = rig
            .delivery(&options)
            .process_due(now(), &options, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!((report.sent, report.failed), (0, 1));
        assert_eq!(hook.count(), 0);
        let channel = rig.channel(created["id"].as_str().unwrap()).await;
        assert!(
            channel["status"]["last_error"]
                .as_str()
                .unwrap()
                .contains("blocked")
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn test_message_reports_the_outcome_and_deleting_removes_the_channel() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        rig.allow_loopback().await;
        let hook = Hook::start(200).await;
        let created = rig.create(&hook, "probe", &["backup_failed"]).await;
        let id = created["id"].as_str().unwrap();
        let (status, body) = rig
            .admin(Method::POST, &format!("{CHANNELS}/{id}/test"), None)
            .await;
        assert_eq!(
            (status, body["ok"].as_bool()),
            (StatusCode::OK, Some(true)),
            "{body}"
        );
        assert_eq!(hook.count(), 1);
        hook.status.store(500, Ordering::SeqCst);
        let (_, body) = rig
            .admin(Method::POST, &format!("{CHANNELS}/{id}/test"), None)
            .await;
        assert_eq!(body["ok"], false);
        assert!(!body["message"].as_str().unwrap().contains("127.0.0.1"));

        let (status, patched) = rig
            .admin(
                Method::PATCH,
                &format!("{CHANNELS}/{id}"),
                Some(json!({ "enabled": false, "events": ["host_offline"] })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{patched}");
        assert_eq!(patched["enabled"], false);
        let (status, _) = rig
            .admin(Method::DELETE, &format!("{CHANNELS}/{id}"), None)
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, list) = rig.admin(Method::GET, CHANNELS, None).await;
        assert_eq!(list, json!([]));
        let actions = rig.world.app.audit.actions();
        assert!(actions.contains(&"notification_channel.create"));
        assert!(actions.contains(&"notification_channel.delete"));
    })
    .await;
}

async fn verify(rig: &Rig, user_id: &str, email: &str) {
    let repo = SqlUserRepo::new(rig.db.clone());
    let (user, email) = (user_id.to_owned(), email.to_owned());
    rig.db
        .tx(move |tx| {
            Box::pin(async move {
                repo.verify_email_in(tx, &user, &email, &timestamp(now()))
                    .await
                    .map(|_| ())
            })
        })
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn email_goes_to_subscribed_users_with_a_verified_address_only() {
    with_each_backend(|db, _| async move {
        let mut rig = rig(db).await;
        let (verified, _) = rig.world.add_user("alice", &[USER_ROLE_ID], &[]).await;
        let (unverified, _) = rig.world.add_user("bob", &[USER_ROLE_ID], &[]).await;
        let (silent, _) = rig.world.add_user("carol", &[USER_ROLE_ID], &[]).await;
        verify(&rig, &verified.id, "alice@example.com").await;
        verify(&rig, &silent.id, "carol@example.com").await;
        for (who, user) in [("alice", &verified), ("bob", &unverified)] {
            let (status, body) = call(
                &rig.world,
                Who::Named(who),
                Method::PUT,
                PREFS,
                Some(json!({ "email": ["backup_failed"] })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{user:?} {body}");
        }
        let recipients = vec![
            verified.id.clone(),
            unverified.id.clone(),
            silent.id.clone(),
        ];
        let dispatcher = rig.world.app.state.dispatcher().unwrap();

        // Until the SMTP settings are verified nothing is queued.
        let before = dispatcher
            .dispatch(&event(EventKind::BackupFailed), &recipients)
            .await;
        assert_eq!((before.in_app, before.emails), (3, 0));

        for (key, value) in [
            ("smtp.host", json!("127.0.0.1")),
            ("smtp.port", json!(2525)),
            ("smtp.tls_mode", json!("insecure_plain")),
            ("smtp.from_address", json!("gameweaver@example.com")),
        ] {
            let (status, body) = rig
                .admin(
                    Method::PATCH,
                    "/api/v1/settings",
                    Some(json!({ key: value })),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        rig.email
            .record(
                &rig.email.config().unwrap(),
                gw_server::email::Proof::Verified,
            )
            .await
            .unwrap();
        assert!(rig.email.is_ready().await);

        let after = dispatcher
            .dispatch(&event(EventKind::BackupFailed), &recipients)
            .await;
        assert_eq!(after.emails, 1);
        let queued = rig.email.outbox(Some("queued"), 10).await.unwrap();
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].to_address, "alice@example.com");
        assert_eq!(queued[0].template, "notification");
        let payload: Value = serde_json::from_str(&queued[0].payload_json).unwrap();
        assert_eq!(payload["path"], "/servers/abc");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn preferences_list_every_event_and_refuse_unknown_ones() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let (status, view) = call(&rig.world, Who::Unrelated, Method::GET, PREFS, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            view["events"].as_array().unwrap().len(),
            EventKind::ALL.len()
        );
        assert_eq!(view["email_ready"], false);
        let (status, view) = call(
            &rig.world,
            Who::Unrelated,
            Method::PUT,
            PREFS,
            Some(json!({ "email": ["server_crashed", "server_crashed"] })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{view}");
        let on: Vec<_> = view["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["email"] == true)
            .map(|e| e["id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(on, ["server_crashed"]);
        let (status, _) = call(
            &rig.world,
            Who::Unrelated,
            Method::PUT,
            PREFS,
            Some(json!({ "email": ["nope"] })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    })
    .await;
}
