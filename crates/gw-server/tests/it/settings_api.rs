//! Runtime settings: the store, the API with its authorization rows, environment forcing,
//! sensitive values, live propagation and the notifications for security settings.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness};

use std::sync::Arc;
use std::time::{Duration, Instant};

use auth_support::Call;
use authz::{Case, Ctx, Relation, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::roles::USER_ROLE_ID;
use gw_db::repo::secrets::SqlSecretRepo;
use gw_protocol::browser::EventPayload;
use gw_server::crypto::{self, KekLocator, SecretStore};
use gw_server::events::{EventBus, Topic};
use gw_server::rbac::catalog::Verb;
use gw_server::settings::{
    SettingDef, SettingKind, Settings, SettingsError, SettingsRegistry, TimeOfDay,
};
use harness::with_each_backend;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

const SETTINGS: &str = "/api/v1/settings";
const UNKNOWN: &str = "/api/v1/settings/anything";

fn registry() -> gw_server::settings::Registry {
    let mut registry = SettingsRegistry::production();
    registry
        .add(SettingDef::new(
            "test.plain_int",
            SettingKind::Int { min: 1, max: 10 },
            json!(5),
            "A number",
        ))
        .add(
            SettingDef::new(
                "test.secret_text",
                SettingKind::String {
                    max_len: 64,
                    check: None,
                },
                json!(""),
                "A secret",
            )
            .sensitive(),
        )
        .add(SettingDef::boolean(
            "test.forced_flag",
            false,
            "Forced by the environment",
        ))
        .add(SettingDef::new(
            "test.daily",
            SettingKind::TimeOfDay,
            json!("04:00"),
            "A time",
        ));
    registry.build().unwrap()
}

fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

async fn store_for(db: &Db, dir: &std::path::Path) -> Arc<SecretStore> {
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
    Arc::new(SecretStore::new(repo, loaded.kek))
}

struct Rig {
    world: World,
    settings: Arc<Settings>,
    store: Arc<SecretStore>,
}

async fn rig(db: Db) -> Rig {
    let mut world = World::new(db.clone()).await;
    world
        .add_user("setmgr", &[USER_ROLE_ID], &[Verb::SettingsManage])
        .await;
    world
        .add_user(
            "setupd",
            &[USER_ROLE_ID],
            &[Verb::SettingsManage, Verb::SystemUpdate],
        )
        .await;
    let store = store_for(&db, world.app.dir.path()).await;
    let settings = Settings::load(
        db,
        Arc::clone(&store),
        Arc::clone(&world.app.state.events),
        registry(),
        env(&[("GW_SETTING__TEST__FORCED_FLAG", "true")]),
    )
    .await
    .unwrap();
    world.app.state = world
        .app
        .state
        .clone()
        .with_secrets((*store).clone())
        .with_settings(Arc::clone(&settings));
    Rig {
        world,
        settings,
        store,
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

async fn patch(world: &World, who: Who, body: Value) -> (StatusCode, Value) {
    call(world, who, Method::PATCH, SETTINGS, Some(body)).await
}

fn find<'a>(listing: &'a Value, key: &str) -> &'a Value {
    listing["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["settings"].as_array().unwrap())
        .find(|s| s["key"] == key)
        .unwrap_or_else(|| panic!("{key} is not listed"))
}

fn plain_int(_: &Ctx) -> Value {
    json!({ "test.plain_int": 7 })
}

fn bad_int(_: &Ctx) -> Value {
    json!({ "test.plain_int": 11 })
}

fn unknown_key(_: &Ctx) -> Value {
    json!({ "nope.nothing": 1 })
}

fn empty(_: &Ctx) -> Value {
    json!({})
}

fn route_cases() -> Vec<Case> {
    use Relation::Own;
    use Who::{Admin, Anonymous, Named, Unrelated};
    let (ok, unauth, forbidden, hidden, invalid) = (
        StatusCode::OK,
        StatusCode::UNAUTHORIZED,
        StatusCode::FORBIDDEN,
        StatusCode::NOT_FOUND,
        StatusCode::BAD_REQUEST,
    );
    vec![
        case(Method::GET, SETTINGS, Anonymous, Own, unauth),
        case(Method::GET, SETTINGS, Unrelated, Own, forbidden),
        case(Method::GET, SETTINGS, Named("setmgr"), Own, ok),
        case(Method::GET, SETTINGS, Admin, Own, ok),
        case(Method::PATCH, SETTINGS, Anonymous, Own, unauth).with_body(plain_int),
        case(Method::PATCH, SETTINGS, Unrelated, Own, forbidden).with_body(plain_int),
        case(Method::PATCH, SETTINGS, Named("setmgr"), Own, ok).with_body(plain_int),
        case(Method::PATCH, SETTINGS, Admin, Own, ok).with_body(plain_int),
        case(Method::PATCH, SETTINGS, Admin, Own, invalid).with_body(bad_int),
        case(Method::PATCH, SETTINGS, Admin, Own, invalid).with_body(unknown_key),
        case(Method::PATCH, SETTINGS, Admin, Own, invalid).with_body(empty),
        case(Method::GET, UNKNOWN, Admin, Own, hidden),
        case(Method::GET, UNKNOWN, Unrelated, Own, hidden),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        authz_cases(&rig.world, &route_cases()).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invalid_value_gets_400_with_the_key_level_message_and_nothing_is_written() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let world = &rig.world;
        let (status, body) = patch(
            world,
            Who::Admin,
            json!({
                "test.plain_int": 7,
                "test.daily": "25:00",
                "auth.registration_enabled": "yes",
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["code"], "validation");
        assert_eq!(
            body["errors"]["test.daily"],
            "must be a time of day as HH:MM"
        );
        assert_eq!(
            body["errors"]["auth.registration_enabled"],
            "must be true or false"
        );
        assert!(body["errors"].get("test.plain_int").is_none());
        assert!(
            body["message"].as_str().unwrap().contains(".daily")
                || body["message"].as_str().unwrap().contains("registration")
        );
        // The valid change in the same request was not applied.
        assert_eq!(rig.settings.get::<i64>("test.plain_int").unwrap(), 5);
        assert!(
            rig.world
                .app
                .audit
                .actions()
                .iter()
                .all(|a| *a != "setting.update")
        );

        let (status, body) = patch(world, Who::Admin, json!({ "test.plain_int": 0 })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["errors"]["test.plain_int"], "must be between 1 and 10");
        assert_eq!(body["message"], "test.plain_int must be between 1 and 10");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn typed_reads_and_resets() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let world = &rig.world;
        let s = &rig.settings;
        assert!(!s.get::<bool>("auth.registration_enabled").unwrap());
        assert_eq!(
            s.get::<Vec<String>>("net.allowed_private_hosts").unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            s.get::<TimeOfDay>("test.daily").unwrap(),
            TimeOfDay { hour: 4, minute: 0 }
        );
        assert!(matches!(
            s.get::<bool>("test.plain_int"),
            Err(SettingsError::Type { .. })
        ));
        assert!(matches!(
            s.get::<bool>("no.such"),
            Err(SettingsError::Unknown(_))
        ));
        assert!(matches!(
            s.get::<String>("test.secret_text"),
            Err(SettingsError::Sensitive(_))
        ));

        let (status, listing) = patch(
            world,
            Who::Admin,
            json!({
                "test.plain_int": 9,
                "test.daily": "23:15",
                "net.allowed_private_hosts": ["intranet.example", "10.0.0.0/8"],
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{listing}");
        assert_eq!(s.get::<i64>("test.plain_int").unwrap(), 9);
        assert_eq!(
            s.get::<TimeOfDay>("test.daily").unwrap().to_string(),
            "23:15"
        );
        assert_eq!(
            s.get::<Vec<String>>("net.allowed_private_hosts").unwrap(),
            ["intranet.example", "10.0.0.0/8"]
        );
        assert_eq!(find(&listing, "test.plain_int")["source"], "stored");
        assert_eq!(find(&listing, "test.plain_int")["default"], 5);

        // A new process loads the stored values.
        let again = Settings::load(
            world.app.db.clone(),
            Arc::clone(&rig.store),
            Arc::new(EventBus::default()),
            registry(),
            Vec::new(),
        )
        .await
        .unwrap();
        assert_eq!(again.get::<i64>("test.plain_int").unwrap(), 9);

        // null restores the default.
        let (status, listing) = patch(world, Who::Admin, json!({ "test.plain_int": null })).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(s.get::<i64>("test.plain_int").unwrap(), 5);
        assert_eq!(find(&listing, "test.plain_int")["source"], "default");

        // Repeating the default writes and audits nothing.
        let before = world.app.audit.events().len();
        let (status, _) = patch(world, Who::Admin, json!({ "test.plain_int": 5 })).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(world.app.audit.events().len(), before);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_env_forced_setting_is_read_only() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let world = &rig.world;
        assert!(rig.settings.get::<bool>("test.forced_flag").unwrap());

        let (_, listing) = call(world, Who::Admin, Method::GET, SETTINGS, None).await;
        let flag = find(&listing, "test.forced_flag");
        assert_eq!(flag["value"], true);
        assert_eq!(flag["source"], "env");
        assert_eq!(flag["read_only"], true);
        assert_eq!(flag["forced_by"], "GW_SETTING__TEST__FORCED_FLAG");
        assert_eq!(find(&listing, "test.plain_int")["read_only"], false);

        let (status, body) = patch(world, Who::Admin, json!({ "test.forced_flag": false })).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "setting_forced");
        assert!(
            body["errors"]["test.forced_flag"]
                .as_str()
                .unwrap()
                .contains("GW_SETTING__TEST__FORCED_FLAG")
        );
        // Resetting it is refused too, and a mixed request changes nothing.
        let (status, _) = patch(world, Who::Admin, json!({ "test.forced_flag": null })).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = patch(
            world,
            Who::Admin,
            json!({ "test.forced_flag": false, "test.plain_int": 8 }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(rig.settings.get::<i64>("test.plain_int").unwrap(), 5);
        assert!(rig.settings.get::<bool>("test.forced_flag").unwrap());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn environment_variables_that_cannot_apply_stop_the_load() {
    with_each_backend(|db, _| async move {
        let dir = tempfile::tempdir().unwrap();
        let store = store_for(&db, dir.path()).await;
        let load = |pairs: &[(&str, &str)]| {
            Settings::load(
                db.clone(),
                Arc::clone(&store),
                Arc::new(EventBus::default()),
                registry(),
                env(pairs),
            )
        };
        for (name, value) in [
            ("GW_SETTING__UPDATES__PG_BIN_DIR", "/usr/bin"),
            ("GW_SETTING__NO__SUCH", "1"),
            ("GW_SETTING__TEST__PLAIN_INT", "99"),
            ("GW_SETTING__TEST__PLAIN_INT", "many"),
            ("GW_SETTING__AUTH__REGISTRATION_ENABLED", "maybe"),
        ] {
            let error = load(&[(name, value)]).await.unwrap_err().to_string();
            assert!(error.starts_with(name), "{error}");
        }
        // An unrelated variable is ignored; valid ones apply with their own syntax.
        let ok = load(&[
            ("GW__HTTP__BIND", "x"),
            ("GW_SETTING__TEST__PLAIN_INT", "3"),
            (
                "GW_SETTING__NET__ALLOWED_PRIVATE_HOSTS",
                "a.example, b.example",
            ),
            ("GW_SETTING__TEST__SECRET_TEXT", "from-the-environment"),
            // A setting that an earlier release had does not stop the server.
            ("GW_SETTING__STEAM__WEB_API_KEY", "left-over"),
        ])
        .await
        .unwrap();
        assert_eq!(ok.get::<i64>("test.plain_int").unwrap(), 3);
        assert_eq!(
            ok.get::<Vec<String>>("net.allowed_private_hosts").unwrap(),
            ["a.example", "b.example"]
        );
        assert_eq!(
            ok.get_secret("test.secret_text")
                .unwrap()
                .unwrap()
                .expose_secret(),
            "from-the-environment"
        );
        for retired in [
            "steam.web_api_key",
            "steam.server_name_patterns",
            "steam.filter_mode",
        ] {
            assert!(ok.def(retired).is_none(), "{retired}");
        }
        let listing = serde_json::to_value(ok.views()).unwrap();
        assert!(!listing.to_string().contains("left-over"));
        let secret = listing
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["key"] == "test.secret_text")
            .unwrap();
        assert_eq!(
            (secret["value"].as_str(), secret["source"].as_str()),
            (Some("********"), Some("env"))
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_reaches_other_processes_and_the_event_bus_within_a_second() {
    with_each_backend(|db, _| async move {
        let rig = rig(db.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        let store = store_for(&db, dir.path()).await;
        let cancel = CancellationToken::new();

        // Another process: its own bus, so it learns of changes by polling.
        let other_process = Settings::load(
            db.clone(),
            Arc::clone(&store),
            Arc::new(EventBus::default()),
            registry(),
            Vec::new(),
        )
        .await
        .unwrap();
        let polling = other_process.spawn_refresher(cancel.clone(), Duration::from_millis(100));

        // Same process, second holder: wakes on the bus event, not on the (hour-long) poll.
        let listener = Settings::load(
            db.clone(),
            Arc::clone(&store),
            Arc::clone(&rig.world.app.state.events),
            registry(),
            Vec::new(),
        )
        .await
        .unwrap();
        let waking = listener.spawn_refresher(cancel.clone(), Duration::from_secs(3600));
        let mut feed = rig
            .world
            .app
            .state
            .events
            .subscribe(&Topic::settings(), None)
            .unwrap();

        let (status, _) = patch(&rig.world, Who::Admin, json!({ "test.plain_int": 2 })).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(rig.settings.get::<i64>("test.plain_int").unwrap(), 2);

        let started = Instant::now();
        while (other_process.get::<i64>("test.plain_int").unwrap() != 2
            || listener.get::<i64>("test.plain_int").unwrap() != 2)
            && started.elapsed() < Duration::from_secs(1)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            other_process.get::<i64>("test.plain_int").unwrap(),
            2,
            "polling process"
        );
        assert_eq!(
            listener.get::<i64>("test.plain_int").unwrap(),
            2,
            "bus-woken holder"
        );

        // The event names the keys and carries no values.
        let event = feed.events.try_recv().unwrap();
        assert_eq!(
            event.payload,
            EventPayload::SettingsChanged {
                keys: vec!["test.plain_int".into()]
            }
        );
        cancel.cancel();
        polling.await.unwrap();
        waking.await.unwrap();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sensitive_value_is_sealed_masked_and_redacted_in_the_audit_trail() {
    with_each_backend(|db, _| async move {
        let rig = rig(db.clone()).await;
        let world = &rig.world;
        let first = auth_support::password();
        let second = auth_support::password();

        let (status, listing) =
            patch(world, Who::Admin, json!({ "test.secret_text": first })).await;
        assert_eq!(status, StatusCode::OK, "{listing}");
        let entry = find(&listing, "test.secret_text");
        assert_eq!(
            (entry["value"].as_str(), entry["sensitive"].clone()),
            (Some("********"), json!(true))
        );
        assert!(entry["default"].is_null());
        let (_, again) = call(world, Who::Admin, Method::GET, SETTINGS, None).await;
        assert!(!again.to_string().contains(&first));
        assert_eq!(
            rig.settings
                .get_secret("test.secret_text")
                .unwrap()
                .unwrap()
                .expose_secret(),
            first
        );
        assert!(matches!(
            rig.settings.get::<String>("test.secret_text"),
            Err(SettingsError::Sensitive(_))
        ));

        // Stored sealed: no plaintext column, one secret row.
        let (value_json, secret_id) = raw_row(&db, "test.secret_text").await;
        assert_eq!(value_json, None);
        assert_eq!(count_secrets(&db).await, 1);
        let id = secret_id.unwrap();
        let binding =
            gw_server::crypto::SecretBinding::new("settings", "test.secret_text", "secret_id");
        assert_eq!(
            rig.store.open(&id, &binding).await.unwrap().expose_secret(),
            first
        );

        // Replacing the value replaces the secret row.
        let (status, _) = patch(world, Who::Admin, json!({ "test.secret_text": second })).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(count_secrets(&db).await, 1);
        assert_eq!(
            rig.settings
                .get_secret("test.secret_text")
                .unwrap()
                .unwrap()
                .expose_secret(),
            second
        );

        // Neither value reached the audit trail, in any field.
        let events = world.app.audit.events();
        let updates: Vec<_> = events
            .iter()
            .filter(|e| e.action == "setting.update")
            .collect();
        assert_eq!(updates.len(), 2);
        for event in &events {
            let text = format!("{event:?}");
            assert!(!text.contains(&first) && !text.contains(&second), "{text}");
        }
        assert_eq!(
            updates[0].changes.as_ref().unwrap(),
            &json!({ "value_sealed": { "before": "[redacted]", "after": "[redacted]" } })
        );

        // Resetting removes both rows.
        let (status, listing) = patch(world, Who::Admin, json!({ "test.secret_text": null })).await;
        assert_eq!(status, StatusCode::OK);
        assert!(find(&listing, "test.secret_text")["value"].is_null());
        assert_eq!(count_secrets(&db).await, 0);
        assert!(
            rig.settings
                .get_secret("test.secret_text")
                .unwrap()
                .is_none()
        );
    })
    .await;
}

async fn raw_row(db: &Db, key: &str) -> (Option<String>, Option<String>) {
    let sql = "SELECT value_json, secret_id FROM settings WHERE key = $1";
    match db {
        Db::Sqlite(p) => sqlx::query_as(sql)
            .bind(key)
            .fetch_one(&p.reader)
            .await
            .unwrap(),
        Db::Postgres(p) => sqlx::query_as(sql)
            .bind(key)
            .fetch_one(&p.pool)
            .await
            .unwrap(),
    }
}

async fn count_secrets(db: &Db) -> i64 {
    let sql = "SELECT COUNT(*) FROM secrets";
    match db {
        Db::Sqlite(p) => sqlx::query_scalar(sql).fetch_one(&p.reader).await.unwrap(),
        Db::Postgres(p) => sqlx::query_scalar(sql).fetch_one(&p.pool).await.unwrap(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn updates_settings_need_system_update_as_well() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let world = &rig.world;
        let body = json!({ "updates.auto_install": true });

        let (_, listing) = call(world, Who::Named("setmgr"), Method::GET, SETTINGS, None).await;
        let entry = find(&listing, "updates.auto_install");
        assert_eq!(entry["read_only"], true);
        assert_eq!(entry["required_verb"], "system.update");
        assert!(
            entry["read_only_reason"]
                .as_str()
                .unwrap()
                .contains("system.update")
        );
        assert_eq!(find(&listing, "test.plain_int")["read_only"], false);

        let (status, refusal) = patch(world, Who::Named("setmgr"), body.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{refusal}");
        assert!(
            refusal["errors"]["updates.auto_install"]
                .as_str()
                .unwrap()
                .contains("system.update")
        );
        assert!(!rig.settings.get::<bool>("updates.auto_install").unwrap());
        let denied = world
            .app
            .audit
            .events()
            .into_iter()
            .filter(|e| e.action == "setting.update")
            .collect::<Vec<_>>();
        assert_eq!(denied.len(), 1);
        assert_eq!(denied[0].outcome, gw_server::audit::AuditOutcome::Denied);

        // One key the caller may not write refuses the whole request.
        let (status, _) = patch(
            world,
            Who::Named("setmgr"),
            json!({ "updates.auto_install": true, "test.plain_int": 3 }),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(rig.settings.get::<i64>("test.plain_int").unwrap(), 5);

        let (status, listing) = patch(world, Who::Named("setupd"), body).await;
        assert_eq!(status, StatusCode::OK, "{listing}");
        assert!(rig.settings.get::<bool>("updates.auto_install").unwrap());
        assert_eq!(find(&listing, "updates.auto_install")["read_only"], false);
        let done = world
            .app
            .audit
            .events()
            .into_iter()
            .find(|e| {
                e.action == "setting.update" && e.outcome == gw_server::audit::AuditOutcome::Success
            })
            .unwrap();
        assert_eq!(
            done.target,
            Some(("setting", "updates.auto_install".to_owned()))
        );
        assert_eq!(
            done.changes.unwrap(),
            json!({ "value": { "before": false, "after": true } })
        );

        // The boot-only database tool directory is not a runtime setting at all.
        let (status, body) = patch(
            world,
            Who::Admin,
            json!({ "updates.pg_bin_dir": "/usr/bin" }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            body["errors"]["updates.pg_bin_dir"],
            "is not a runtime setting"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn step_up_toggles_default_on_and_only_an_admin_changes_them() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let world = &rig.world;
        let toggles = [
            "auth.stepup.updates",
            "auth.stepup.users_roles",
            "auth.stepup.tokens",
            "auth.stepup.secrets",
            "auth.stepup.hosts",
        ];
        for key in toggles {
            assert!(
                rig.settings.get::<bool>(key).unwrap(),
                "{key} defaults to on"
            );
        }

        // A settings.manage holder who is not an Admin sees them as read-only and cannot write.
        let (_, listing) = call(world, Who::Named("setmgr"), Method::GET, SETTINGS, None).await;
        let entry = find(&listing, "auth.stepup.tokens");
        assert_eq!(
            (entry["read_only"].clone(), entry["admin_only"].clone()),
            (json!(true), json!(true))
        );
        let (status, _) = patch(
            world,
            Who::Named("setmgr"),
            json!({ "auth.stepup.tokens": false }),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        // Even with every verb, a non-Admin is refused.
        let (status, _) = patch(
            world,
            Who::Named("setupd"),
            json!({ "auth.stepup.updates": false }),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(rig.settings.get::<bool>("auth.stepup.tokens").unwrap());

        let (status, listing) =
            patch(world, Who::Admin, json!({ "auth.stepup.tokens": false })).await;
        assert_eq!(status, StatusCode::OK, "{listing}");
        assert!(!rig.settings.get::<bool>("auth.stepup.tokens").unwrap());
        assert_eq!(find(&listing, "auth.stepup.tokens")["read_only"], false);

        // The trail keeps the toggle's values; the key name does not trigger redaction.
        let event = world
            .app
            .audit
            .events()
            .into_iter()
            .find(|e| {
                e.action == "setting.update" && e.outcome == gw_server::audit::AuditOutcome::Success
            })
            .unwrap();
        assert_eq!(
            event.target,
            Some(("setting", "auth.stepup.tokens".to_owned()))
        );
        assert_eq!(
            event.changes.unwrap(),
            json!({ "value": { "before": true, "after": false } })
        );
        assert!(event.actor.id().is_some());
        let stored_by: Option<String> = {
            let sql = "SELECT updated_by FROM settings WHERE key = 'auth.stepup.tokens'";
            match &world.app.db {
                Db::Sqlite(p) => sqlx::query_scalar(sql).fetch_one(&p.reader).await.unwrap(),
                Db::Postgres(p) => sqlx::query_scalar(sql).fetch_one(&p.pool).await.unwrap(),
            }
        };
        assert_eq!(stored_by.as_deref(), Some(world.admin.0.id.as_str()));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn security_settings_notify_the_admins_and_other_settings_do_not() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let world = &rig.world;
        let notifier = world.app.state.notifier().unwrap();
        let admin = &world.admin.0.id;
        let count = |n: gw_protocol::browser::NotificationList| n.items.len();

        let (status, _) = patch(world, Who::Admin, json!({ "test.plain_int": 6 })).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            count(notifier.list(admin, false, None, None).await.unwrap()),
            0
        );

        let (status, _) = patch(
            world,
            Who::Named("setmgr"),
            json!({ "net.allowed_private_hosts": ["a.example"] }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let list = notifier.list(admin, false, None, None).await.unwrap();
        assert_eq!(list.items.len(), 1);
        let note = &list.items[0];
        assert_eq!(note.title, "Security settings changed");
        assert!(
            note.body.contains("net.allowed_private_hosts"),
            "{}",
            note.body
        );
        assert!(note.body.contains("setmgr"));
        // Values are not repeated in the notification.
        assert!(!note.body.contains("a.example"));
        // Accounts that are not Admins are not told.
        let other = &world.owner.0.id;
        assert_eq!(
            count(notifier.list(other, false, None, None).await.unwrap()),
            0
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn banners_are_validated_and_reach_every_signed_in_session() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let world = &rig.world;
        let banner = |level: &str, markdown: &str| {
            json!({ "enabled": true, "level": level, "markdown": markdown })
        };

        for bad in [
            banner("critical", "x"),
            banner("info", &"a".repeat(2049)),
            json!({ "enabled": true, "level": "info", "markdown": "x", "html": "<b>" }),
        ] {
            let (status, body) = patch(world, Who::Admin, json!({ "ui.banner_top": bad })).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert!(body["errors"]["ui.banner_top"].is_string(), "{body}");
        }

        let (_, session) = call(world, Who::Owner, Method::GET, "/api/v1/session", None).await;
        assert!(session["banners"]["top"].is_null(), "{session}");

        let text = "Maintenance <img src=x onerror=alert(1)>";
        let (status, body) = patch(
            world,
            Who::Admin,
            json!({ "ui.banner_top": banner("warning", text) }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (_, session) = call(world, Who::Owner, Method::GET, "/api/v1/session", None).await;
        assert_eq!(session["banners"]["top"]["markdown"], text);
        assert_eq!(session["banners"]["top"]["level"], "warning");
        assert!(session["banners"]["bottom"].is_null());

        // A user without the permission cannot change a banner.
        let (status, _) = patch(
            world,
            Who::Owner,
            json!({ "ui.banner_bottom": banner("info", "x") }),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    })
    .await;
}
