//! Sign-in through identity providers end to end against an in-process provider: state and
//! browser binding, ID token validation, key rotation, linking and auto-provisioning,
//! Discord and Spotify, the MFA gate and provider step-up, credential changes, SSO-only
//! mode, the SSRF guard and the authorization rows of every route.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "support/authz.rs"]
mod authz;
#[path = "support/fake_idp.rs"]
mod fake_idp;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use auth_support::{Call, Reply};
use authz::{Relation, Who, World, authz_cases, case};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use fake_idp::{Alg, Authorization, FakeIdp, Tamper};
use gw_db::Db;
use gw_db::repo::roles::{ADMIN_ROLE_ID, OPERATOR_ROLE_ID, RoleRepo, SqlRoleRepo, USER_ROLE_ID};
use gw_db::repo::secrets::SqlSecretRepo;
use gw_db::repo::users::UserRow;
use gw_server::auth::oidc::OidcState;
use gw_server::auth::{now, timestamp};
use gw_server::crypto::{self, KekLocator, SecretStore};
use gw_server::rbac::catalog::Verb;
use gw_server::settings::{Settings, SettingsRegistry};
use harness::with_each_backend;
use serde_json::{Value, json};
use totp_rs::{Algorithm, Builder, Secret};

const PUBLIC_URL: &str = "https://gw.example.com";
const PROVIDERS: &str = "/api/v1/identity-providers";
const PUBLIC_PROVIDERS: &str = "/api/v1/auth/providers";
const SESSION: &str = "/api/v1/session";
const SETTINGS: &str = "/api/v1/settings";
const CATALOG: &str = "/api/v1/permissions/catalog";
const IDENTITIES: &str = "/api/v1/me/identities";
const ROLES: &str = "/api/v1/roles";
const OIDC_COOKIE: &str = "__Host-gw_oidc";
const SESSION_COOKIE: &str = "__Host-gw_session";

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

/// ID token claims of a user with a verified email address.
fn claims(sub: &str) -> Value {
    json!({
        "sub": sub,
        "email": format!("{sub}@idp.example"),
        "email_verified": true,
        "preferred_username": sub,
        "name": sub,
    })
}

fn with(mut base: Value, extra: &Value) -> Value {
    for (key, value) in extra.as_object().unwrap() {
        base[key] = value.clone();
    }
    base
}

fn code_of(reply: &Reply) -> &str {
    reply.body["code"].as_str().unwrap_or_default()
}

fn location(reply: &Reply) -> String {
    reply
        .headers
        .get(header::LOCATION)
        .map_or_else(String::new, |v| v.to_str().unwrap().to_owned())
}

fn set_cookie(reply: &Reply, name: &str) -> Option<String> {
    reply
        .headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|v| {
            let (pair, _) = v.split_once(';')?;
            let (key, value) = pair.split_once('=')?;
            (key == name).then(|| value.to_owned())
        })
}

/// The session cookie of a successful callback.
fn signed_in(reply: &Reply) -> String {
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{reply:?}");
    assert!(
        location(reply).contains("&result=ok"),
        "{}",
        location(reply)
    );
    reply.session_cookie().expect("a session cookie")
}

fn error_location(flow: &str, reason: &str) -> String {
    format!("/login/sso?flow={flow}&result=error&reason={reason}")
}

/// The authenticator code for `secret` now.
fn totp(secret: &str) -> String {
    let totp = Builder::new()
        .with_algorithm(Algorithm::SHA1)
        .with_secret(Secret::try_from_base32(secret).unwrap())
        .build()
        .unwrap();
    totp.generate(u64::try_from(now().unix_timestamp()).unwrap())
        .to_string()
}

struct Rig {
    world: World,
    idp: FakeIdp,
    admin: String,
    next_ip: AtomicU8,
}

impl Rig {
    /// A seeded world with secrets, settings, a public URL and a key-set refresh without
    /// cooldown, the provider on loopback and the loopback address allowlisted.
    async fn new(db: Db) -> Self {
        let mut world = World::new(db.clone()).await;
        let store = store_for(&db, world.app.dir.path()).await;
        let settings = Settings::load(
            db,
            Arc::new(store.clone()),
            Arc::clone(&world.app.state.events),
            SettingsRegistry::production().build().unwrap(),
            Vec::new(),
        )
        .await
        .unwrap();
        let mut state = world
            .app
            .state
            .clone()
            .with_secrets(store)
            .with_settings(settings);
        let mut config = (*state.config).clone();
        config.http.public_url = Some(PUBLIC_URL.to_owned());
        state.config = Arc::new(config);
        state.oidc = Arc::new(OidcState::default().with_jwks_cooldown(Duration::ZERO));
        world.app.state = state;
        let admin = world.session_for(Who::Admin).await.unwrap();
        let rig = Self {
            world,
            idp: FakeIdp::start().await,
            admin,
            next_ip: AtomicU8::new(1),
        };
        rig.allow(&["127.0.0.1"]).await;
        rig
    }

    async fn allow(&self, hosts: &[&str]) {
        let reply = self
            .send(
                Method::PATCH,
                SETTINGS,
                &[(SESSION_COOKIE, &self.admin)],
                Some(json!({ "net.allowed_private_hosts": hosts })),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
    }

    fn ip(&self) -> IpAddr {
        let last = self.next_ip.fetch_add(1, Ordering::Relaxed).max(1);
        IpAddr::V4(Ipv4Addr::new(198, 51, 100, last))
    }

    async fn send(
        &self,
        method: Method,
        uri: &str,
        cookies: &[(&str, &str)],
        body: Option<Value>,
    ) -> Reply {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("x-gw-csrf", "1");
        let cookie = cookies
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ");
        if !cookie.is_empty() {
            builder = builder.header(header::COOKIE, cookie);
        }
        let body = match body {
            Some(json) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(json.to_string())
            }
            None => Body::empty(),
        };
        let mut request = builder.body(body).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(self.ip(), 40000)));
        self.world.app.send(request).await
    }

    async fn get(&self, uri: &str, session: &str) -> Reply {
        self.send(Method::GET, uri, &[(SESSION_COOKIE, session)], None)
            .await
    }

    async fn as_admin(&self, method: Method, uri: &str, body: Option<Value>) -> Reply {
        self.send(method, uri, &[(SESSION_COOKIE, &self.admin)], body)
            .await
    }

    /// Settings of an OIDC provider at the fake issuer.
    fn oidc_settings(&self, extra: &Value) -> Value {
        with(
            json!({
                "display_name": "Corp",
                "issuer": self.idp.base,
                "client_id": self.idp.client_id,
                "client_secret": self.idp.client_secret,
            }),
            extra,
        )
    }

    /// Settings of a Discord or Spotify provider whose endpoints point at the fake provider.
    fn oauth_settings(&self, profile_path: &str) -> Value {
        let base = &self.idp.base;
        json!({
            "display_name": "OAuth",
            "client_id": self.idp.client_id,
            "client_secret": self.idp.client_secret,
            "authorization_url": format!("{base}/authorize"),
            "token_url": format!("{base}/token"),
            "userinfo_url": format!("{base}{profile_path}"),
        })
    }

    async fn create(&self, slug: &str, kind: &str, settings: Value) -> Reply {
        let body = with(settings, &json!({ "slug": slug, "kind": kind }));
        self.as_admin(Method::POST, PROVIDERS, Some(body)).await
    }

    /// Create a provider; returns its id.
    async fn provider(&self, slug: &str, kind: &str, settings: Value) -> String {
        let reply = self.create(slug, kind, settings).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{reply:?}");
        reply.body["id"].as_str().unwrap().to_owned()
    }

    /// Start a sign-in; returns the provider URL and the binding cookie.
    async fn begin(&self, slug: &str, return_to: Option<&str>) -> (String, String) {
        let mut uri = format!("/api/v1/auth/oidc/{slug}/start");
        if let Some(path) = return_to {
            uri.push_str("?return_to=");
            gw_common::net::encode_component(&mut uri, path);
        }
        let reply = self.send(Method::GET, &uri, &[], None).await;
        assert_eq!(reply.status, StatusCode::SEE_OTHER, "{reply:?}");
        assert_eq!(reply.headers[header::CACHE_CONTROL], "no-store");
        let cookie = set_cookie(&reply, OIDC_COOKIE).expect("binding cookie");
        (location(&reply), cookie)
    }

    /// Start a link or re-authentication from `session`; returns the provider URL and the
    /// binding cookie.
    async fn begin_signed_in(&self, path: &str, session: &str) -> (String, String) {
        let reply = self
            .send(Method::POST, path, &[(SESSION_COOKIE, session)], None)
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
        let cookie = set_cookie(&reply, OIDC_COOKIE).expect("binding cookie");
        (
            reply.body["redirect_url"].as_str().unwrap().to_owned(),
            cookie,
        )
    }

    async fn callback(
        &self,
        slug: &str,
        auth: &Authorization,
        binding: Option<&str>,
        session: Option<&str>,
    ) -> Reply {
        let uri = format!(
            "/api/v1/auth/oidc/{slug}/callback?code={}&state={}",
            auth.code, auth.state
        );
        let mut cookies = Vec::new();
        if let Some(binding) = binding {
            cookies.push((OIDC_COOKIE, binding));
        }
        if let Some(session) = session {
            cookies.push((SESSION_COOKIE, session));
        }
        self.send(Method::GET, &uri, &cookies, None).await
    }

    /// A whole sign-in as the user described by `claims`.
    async fn login(&self, slug: &str, claims: Value) -> Reply {
        let (url, binding) = self.begin(slug, None).await;
        let auth = self.idp.authorize(&url, claims);
        self.callback(slug, &auth, Some(&binding), None).await
    }

    /// Link the identity described by `claims` to `session`'s account.
    async fn link(&self, slug: &str, session: &str, claims: Value) -> Reply {
        let path = format!("{IDENTITIES}/{slug}/link");
        let (url, binding) = self.begin_signed_in(&path, session).await;
        let auth = self.idp.authorize(&url, claims);
        self.callback(slug, &auth, Some(&binding), Some(session))
            .await
    }

    async fn password_login(&self, user: &(UserRow, String)) -> String {
        let reply = self
            .send(
                Method::POST,
                "/api/v1/auth/login",
                &[],
                Some(json!({ "username": user.0.username, "password": user.1, "local": true })),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
        reply.session_cookie().unwrap()
    }

    async fn roles_of(&self, user_id: &str) -> Vec<String> {
        SqlRoleRepo::new(self.world.db().clone())
            .roles_of_user(user_id)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect()
    }

    /// Whether `session` holds `host.view` globally, as the Operator role grants.
    async fn views_hosts(&self, session: &str) -> bool {
        let me = self.get(SESSION, session).await;
        assert_eq!(me.status, StatusCode::OK, "{me:?}");
        me.body["permissions"]["verbs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "host.view")
    }

    async fn user_id(&self, session: &str) -> String {
        let me = self.get(SESSION, session).await;
        assert_eq!(me.status, StatusCode::OK, "{me:?}");
        me.body["user"]["id"].as_str().unwrap().to_owned()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn oidc_sign_in_checks_state_binding_and_every_id_token_rule() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        let created = rig
            .create("corp", "oidc", rig.oidc_settings(&json!({})))
            .await;
        assert_eq!(created.status, StatusCode::CREATED, "{created:?}");
        assert_eq!(created.body["client_secret_set"], true);
        assert!(created.body.get("client_secret").is_none());
        assert_eq!(
            created.body["redirect_uri"],
            format!("{PUBLIC_URL}/api/v1/auth/oidc/corp/callback")
        );
        let leaked = rig
            .world
            .app
            .audit
            .events()
            .iter()
            .any(|e| format!("{e:?}").contains(&rig.idp.client_secret));
        assert!(!leaked, "the client secret reached the audit trail");

        let alice = rig
            .world
            .app
            .user_with_roles("alice", &[USER_ROLE_ID])
            .await;
        let password_session = rig.password_login(&alice).await;
        let linked = rig
            .link("corp", &password_session, claims("alice-sub"))
            .await;
        assert_eq!(linked.status, StatusCode::SEE_OTHER, "{linked:?}");
        assert_eq!(
            location(&linked),
            "/login/sso?flow=link&result=ok&return_to=%2F"
        );

        // A successful sign-in with the request the provider received checked.
        let (url, binding) = rig.begin("corp", Some("/servers?tab=log")).await;
        let auth = rig.idp.authorize(&url, claims("alice-sub"));
        assert_eq!(
            auth.params["redirect_uri"],
            format!("{PUBLIC_URL}/api/v1/auth/oidc/corp/callback")
        );
        assert!(auth.params["scope"].split(' ').any(|s| s == "openid"));
        assert_eq!(auth.params["nonce"].len(), 43);
        assert_eq!(auth.state.len(), 64);
        let reply = rig.callback("corp", &auth, Some(&binding), None).await;
        let session = signed_in(&reply);
        assert_eq!(
            location(&reply),
            "/login/sso?flow=login&result=ok&return_to=%2Fservers%3Ftab%3Dlog"
        );
        assert_eq!(set_cookie(&reply, OIDC_COOKIE).as_deref(), Some(""));
        let me = rig.get(SESSION, &session).await;
        assert_eq!(me.body["user"]["username"], "alice");
        let login_event = rig
            .world
            .app
            .audit
            .events()
            .into_iter()
            .rfind(|e| e.action == "auth.login")
            .unwrap();
        assert!(login_event.is_security());

        // The state is single use.
        let again = rig.callback("corp", &auth, Some(&binding), None).await;
        assert_eq!(again.status, StatusCode::BAD_REQUEST, "{again:?}");
        assert_eq!(code_of(&again), "oidc_state_invalid");
        assert!(again.session_cookie().is_none());

        // A tampered state, a missing cookie and another browser's cookie are refused.
        let (url, binding) = rig.begin("corp", None).await;
        let (_, other_binding) = rig.begin("corp", None).await;
        let mut auth = rig.idp.authorize(&url, claims("alice-sub"));
        let state = auth.state.clone();
        let flipped = if state.starts_with('0') { "1" } else { "0" };
        auth.state = format!("{flipped}{}", &state[1..]);
        let tampered = rig.callback("corp", &auth, Some(&binding), None).await;
        assert_eq!(tampered.status, StatusCode::BAD_REQUEST);
        assert_eq!(code_of(&tampered), "oidc_state_invalid");
        auth.state = "not-hex".into();
        let garbage = rig.callback("corp", &auth, Some(&binding), None).await;
        assert_eq!(garbage.status, StatusCode::BAD_REQUEST);
        auth.state = state;
        let foreign = rig
            .callback("corp", &auth, Some(&other_binding), None)
            .await;
        assert_eq!(foreign.status, StatusCode::BAD_REQUEST);
        assert_eq!(code_of(&foreign), "oidc_state_invalid");
        // The failed attempt used the state up.
        let late = rig.callback("corp", &auth, Some(&binding), None).await;
        assert_eq!(late.status, StatusCode::BAD_REQUEST);
        let (url, _) = rig.begin("corp", None).await;
        let auth = rig.idp.authorize(&url, claims("alice-sub"));
        let cookieless = rig.callback("corp", &auth, None, None).await;
        assert_eq!(cookieless.status, StatusCode::BAD_REQUEST);
        // A state started for one provider does not finish at another.
        rig.provider("other", "oidc", rig.oidc_settings(&json!({})))
            .await;
        let (url, binding) = rig.begin("corp", None).await;
        let auth = rig.idp.authorize(&url, claims("alice-sub"));
        let crossed = rig.callback("other", &auth, Some(&binding), None).await;
        assert_eq!(crossed.status, StatusCode::BAD_REQUEST);

        // Only same-origin paths survive as the place to continue.
        for evil in [
            "https://evil.example/",
            "//evil.example/x",
            "/\\evil.example",
            "javascript:alert(1)",
        ] {
            let (url, binding) = rig.begin("corp", Some(evil)).await;
            let auth = rig.idp.authorize(&url, claims("alice-sub"));
            let reply = rig.callback("corp", &auth, Some(&binding), None).await;
            signed_in(&reply);
            assert_eq!(
                location(&reply),
                "/login/sso?flow=login&result=ok&return_to=%2F",
                "{evil}"
            );
        }

        // Every token defect fails the sign-in without a session.
        let before = rig.idp.token_calls();
        for tamper in [
            Tamper::Signature,
            Tamper::AlgNone,
            Tamper::Audience,
            Tamper::Nonce,
            Tamper::Expired,
            Tamper::Issuer,
            Tamper::UnpublishedKey,
        ] {
            rig.idp.tamper_next(tamper);
            let reply = rig.login("corp", claims("alice-sub")).await;
            assert_eq!(reply.status, StatusCode::SEE_OTHER, "{tamper:?}");
            assert_eq!(
                location(&reply),
                error_location("login", "token_rejected"),
                "{tamper:?}"
            );
            assert!(reply.session_cookie().is_none(), "{tamper:?}");
        }
        assert_eq!(rig.idp.token_calls(), before + 7);

        // Each accepted algorithm verifies, and a rotated key is fetched on first use.
        for alg in [Alg::Es256, Alg::EdDsa, Alg::Rs256] {
            rig.idp.use_alg(alg);
            signed_in(&rig.login("corp", claims("alice-sub")).await);
        }
        let fetched = rig.idp.jwks_calls();
        signed_in(&rig.login("corp", claims("alice-sub")).await);
        assert_eq!(rig.idp.jwks_calls(), fetched, "the key set is cached");
        rig.idp.rotate(Alg::Rs256);
        signed_in(&rig.login("corp", claims("alice-sub")).await);
        assert_eq!(rig.idp.jwks_calls(), fetched + 1);

        // Unlinked identities and refusals at the provider.
        let stranger = rig.login("corp", claims("stranger")).await;
        assert_eq!(location(&stranger), error_location("login", "not_linked"));
        let (url, binding) = rig.begin("corp", None).await;
        let auth = rig.idp.authorize(&url, claims("alice-sub"));
        let uri = format!(
            "/api/v1/auth/oidc/corp/callback?error=access_denied&state={}",
            auth.state
        );
        let denied = rig
            .send(Method::GET, &uri, &[(OIDC_COOKIE, &binding)], None)
            .await;
        assert_eq!(
            location(&denied),
            error_location("login", "provider_denied")
        );

        // Unknown and disabled providers do not start.
        let unknown = rig
            .send(Method::GET, "/api/v1/auth/oidc/nope/start", &[], None)
            .await;
        assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_provisioning_needs_a_verified_unused_email_and_groups_map_live() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        rig.provider(
            "corp",
            "oidc",
            rig.oidc_settings(&json!({
                "allow_auto_provision": true,
                "groups_claim": "groups",
                "role_mappings": [{ "group": "gw-ops", "role_id": OPERATOR_ROLE_ID }],
            })),
        )
        .await;
        let alice = rig
            .world
            .app
            .user_with_roles("alice", &[USER_ROLE_ID])
            .await;
        let users_before = rig.world.app.audit.actions().len();

        let unverified = with(claims("new-1"), &json!({ "email_verified": false }));
        let reply = rig.login("corp", unverified).await;
        assert_eq!(location(&reply), error_location("login", "not_linked"));
        let missing = with(claims("new-1"), &json!({ "email": null }));
        let reply = rig.login("corp", missing).await;
        assert_eq!(location(&reply), error_location("login", "not_linked"));

        // An email address never attaches an identity to an existing account.
        let taken = with(
            claims("new-2"),
            &json!({ "email": alice.0.email.clone().unwrap().to_uppercase() }),
        );
        let reply = rig.login("corp", taken).await;
        assert_eq!(location(&reply), error_location("login", "not_linked"));
        let alice_session = rig.password_login(&alice).await;
        assert_eq!(rig.get(IDENTITIES, &alice_session).await.body, json!([]));
        assert!(
            !rig.world.app.audit.actions()[users_before..].contains(&"user.create"),
            "no account was created"
        );

        // A verified, unused address creates the account with the mapped roles only.
        let fresh = with(
            claims("new-3"),
            &json!({ "groups": ["gw-ops", "unmapped"] }),
        );
        let first = signed_in(&rig.login("corp", fresh).await);
        let me = rig.get(SESSION, &first).await;
        assert_eq!(me.body["user"]["username"], "new-3");
        assert_eq!(me.body["user"]["email_verified"], true);
        let id = me.body["user"]["id"].as_str().unwrap().to_owned();
        assert_eq!(rig.roles_of(&id).await, vec![OPERATOR_ROLE_ID.to_owned()]);
        assert!(rig.world.app.audit.actions().contains(&"user.create"));

        // Leaving the group removes the role at the next sign-in; earlier sessions stay
        // signed in and see the change on their next request.
        let left = with(claims("new-3"), &json!({ "groups": [] }));
        let second = signed_in(&rig.login("corp", left).await);
        assert_eq!(rig.user_id(&second).await, id, "the same account");
        assert_eq!(rig.roles_of(&id).await, Vec::<String>::new());
        let still = rig.get(SESSION, &first).await;
        assert_eq!(still.status, StatusCode::OK, "{still:?}");
        assert!(!rig.views_hosts(&first).await);
        let back = with(claims("new-3"), &json!({ "groups": ["gw-ops"] }));
        signed_in(&rig.login("corp", back).await);
        assert!(
            rig.views_hosts(&first).await,
            "applied to the earlier session"
        );

        // The account has no password, so its only identity cannot be unlinked.
        let links = rig.get(IDENTITIES, &first).await;
        let link_id = links.body[0]["id"].as_str().unwrap().to_owned();
        let refused = rig
            .send(
                Method::DELETE,
                &format!("{IDENTITIES}/{link_id}"),
                &[(SESSION_COOKIE, &first)],
                None,
            )
            .await;
        assert_eq!(refused.status, StatusCode::CONFLICT);
        assert_eq!(code_of(&refused), "last_sign_in_method");
        // Another account's link is not found.
        let foreign = rig
            .send(
                Method::DELETE,
                &format!("{IDENTITIES}/{link_id}"),
                &[(SESSION_COOKIE, &alice_session)],
                None,
            )
            .await;
        assert_eq!(foreign.status, StatusCode::NOT_FOUND);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn discord_and_spotify_link_on_the_provider_user_id() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        rig.provider("discord", "discord", rig.oauth_settings("/users/@me"))
            .await;
        rig.provider("spotify", "spotify", rig.oauth_settings("/v1/me"))
            .await;
        let refused = rig
            .create(
                "discord2",
                "discord",
                with(rig.oauth_settings("/users/@me"), &json!({ "satisfies_mfa": true })),
            )
            .await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{refused:?}");

        let alice = rig.world.app.user_with_roles("alice", &[USER_ROLE_ID]).await;
        let session = rig.password_login(&alice).await;
        let profiles = [
            (
                "discord",
                json!({ "id": "80351110224678912", "username": "alice", "email": "alice@discord.example", "verified": true }),
                json!({ "id": "80351110224678913", "username": "mallory", "email": "alice@discord.example", "verified": true }),
            ),
            (
                "spotify",
                json!({ "id": "alice-spotify", "display_name": "Alice", "email": "alice@spotify.example" }),
                json!({ "id": "mallory-spotify", "display_name": "Alice", "email": "alice@spotify.example" }),
            ),
        ];
        for (slug, profile, other) in profiles {
            let path = format!("{IDENTITIES}/{slug}/link");
            let (url, binding) = rig.begin_signed_in(&path, &session).await;
            let auth = rig.idp.authorize(&url, profile.clone());
            assert!(!auth.params.contains_key("nonce"), "{slug}");
            let linked = rig.callback(slug, &auth, Some(&binding), Some(&session)).await;
            assert_eq!(
                location(&linked),
                "/login/sso?flow=link&result=ok&return_to=%2F",
                "{slug}"
            );

            let signed = signed_in(&rig.login(slug, profile.clone()).await);
            assert_eq!(rig.user_id(&signed).await, alice.0.id, "{slug}");
            let stranger = rig.login(slug, other).await;
            assert_eq!(
                location(&stranger),
                error_location("login", "not_linked"),
                "{slug}"
            );

            let (url, binding) = rig.begin(slug, None).await;
            let mut auth = rig.idp.authorize(&url, profile);
            auth.state = auth.state.chars().rev().collect();
            let tampered = rig.callback(slug, &auth, Some(&binding), None).await;
            assert_eq!(tampered.status, StatusCode::BAD_REQUEST, "{slug}");
            assert_eq!(code_of(&tampered), "oidc_state_invalid");
        }
        let identities = rig.get(IDENTITIES, &session).await;
        assert_eq!(identities.body.as_array().unwrap().len(), 2);
        assert_eq!(identities.body[0]["reauth_supported"], false);
        // They cannot be made to sign the user in again, so re-authentication is refused.
        for slug in ["discord", "spotify"] {
            let refused = rig
                .send(
                    Method::POST,
                    &format!("/api/v1/auth/oidc/{slug}/reauth"),
                    &[(SESSION_COOKIE, &session)],
                    None,
                )
                .await;
            assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{slug}");
            assert_eq!(code_of(&refused), "reauth_unsupported", "{slug}");
        }
    })
    .await;
}

/// A custom role requiring MFA and granting `server.view`; created without the requirement.
async fn mfa_role(rig: &Rig) -> String {
    let reply = rig
        .as_admin(
            Method::POST,
            ROLES,
            Some(json!({ "name": "SSO MFA", "verbs": ["server.view"], "require_mfa": false })),
        )
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{reply:?}");
    reply.body["id"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_mfa_counts_only_when_trusted_and_the_token_matches() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        rig.provider("plain", "oidc", rig.oidc_settings(&json!({})))
            .await;
        rig.provider(
            "strict",
            "oidc",
            rig.oidc_settings(&json!({ "satisfies_mfa": true, "required_amr": ["mfa", "otp"] })),
        )
        .await;
        rig.provider(
            "gold",
            "oidc",
            rig.oidc_settings(&json!({ "satisfies_mfa": true, "required_acr": "gold" })),
        )
        .await;
        let role = mfa_role(&rig).await;
        let carol = rig
            .world
            .app
            .user_with_roles("carol", &[USER_ROLE_ID, &role])
            .await;
        let session = rig.password_login(&carol).await;
        for slug in ["plain", "strict", "gold"] {
            let linked = rig.link(slug, &session, claims("carol-sub")).await;
            assert!(location(&linked).contains("result=ok"), "{linked:?}");
        }
        let reply = rig
            .as_admin(
                Method::PATCH,
                &format!("{ROLES}/{role}"),
                Some(json!({ "require_mfa": true })),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{reply:?}");

        let mfa = |amr: &[&str], acr: Option<&str>| {
            with(claims("carol-sub"), &json!({ "amr": amr, "acr": acr }))
        };
        // Untrusted provider, or a trusted one without the required method or class: the
        // account still has to set up its own second factor.
        for (slug, token) in [
            ("plain", mfa(&["pwd", "mfa"], None)),
            ("strict", mfa(&["pwd"], None)),
            ("gold", mfa(&["mfa"], Some("silver"))),
        ] {
            let session = signed_in(&rig.login(slug, token).await);
            let info = rig.get(SESSION, &session).await;
            assert_eq!(info.body["session"]["mfa_satisfied"], false, "{slug}");
            let catalog = rig.get(CATALOG, &session).await;
            assert_eq!(code_of(&catalog), "mfa_enrollment_required", "{slug}");
        }
        // Trusted with a matching method or class: satisfied and fresh.
        for (slug, token) in [
            ("strict", mfa(&["pwd", "otp"], None)),
            ("gold", mfa(&[], Some("gold"))),
        ] {
            let session = signed_in(&rig.login(slug, token).await);
            let info = rig.get(SESSION, &session).await;
            assert_eq!(info.body["session"]["mfa_satisfied"], true, "{slug}");
            assert!(
                info.body["session"]["mfa_verified_at"].is_string(),
                "{slug}"
            );
            assert_eq!(rig.get(CATALOG, &session).await.status, StatusCode::OK);
        }
    })
    .await;
}

/// Set `mfa_verified_at` of every session to `minutes` ago.
async fn age_verification(db: &Db, minutes: i64) {
    let at = timestamp(now() - time::Duration::minutes(minutes));
    let sql = "UPDATE sessions SET mfa_verified_at = $1";
    match db {
        Db::Sqlite(p) => {
            sqlx::query(sql).bind(&at).execute(&p.writer).await.unwrap();
        }
        Db::Postgres(p) => {
            sqlx::query(sql).bind(&at).execute(&p.pool).await.unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_users_step_up_by_signing_in_at_the_provider_again() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db.clone()).await;
        let strict_settings =
            rig.oidc_settings(&json!({ "satisfies_mfa": true, "required_amr": ["mfa"] }));
        let strict = rig
            .provider("strict", "oidc", strict_settings.clone())
            .await;
        rig.provider("plain", "oidc", rig.oidc_settings(&json!({})))
            .await;
        let boss = rig
            .world
            .app
            .user_with_roles("boss", &[ADMIN_ROLE_ID])
            .await;
        let password_session = rig.password_login(&boss).await;
        for slug in ["strict", "plain"] {
            let linked = rig.link(slug, &password_session, claims("boss-sub")).await;
            assert!(location(&linked).contains("result=ok"), "{linked:?}");
        }
        let token = |amr: &[&str], auth_time: i64| {
            with(
                claims("boss-sub"),
                &json!({ "amr": amr, "auth_time": auth_time }),
            )
        };
        let at = now().unix_timestamp();
        let session = signed_in(&rig.login("strict", token(&["mfa"], at)).await);
        let update = |version: i64| {
            let body = with(strict_settings.clone(), &json!({ "version": version }));
            let path = format!("{PROVIDERS}/{strict}");
            let session = session.clone();
            let rig = &rig;
            async move {
                rig.send(
                    Method::PUT,
                    &path,
                    &[(SESSION_COOKIE, &session)],
                    Some(body),
                )
                .await
            }
        };
        // Fresh from the provider sign-in: a secret change goes through.
        let reply = update(1).await;
        assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
        age_verification(&db, 11).await;
        let stale = update(2).await;
        assert_eq!(stale.status, StatusCode::FORBIDDEN, "{stale:?}");
        assert_eq!(code_of(&stale), "mfa_stepup_required");

        // A provider that is not trusted can re-authenticate, but that is no second factor.
        let (url, binding) = rig
            .begin_signed_in("/api/v1/auth/oidc/plain/reauth", &session)
            .await;
        let auth = rig
            .idp
            .authorize(&url, token(&["mfa"], now().unix_timestamp()));
        let reply = rig
            .callback("plain", &auth, Some(&binding), Some(&session))
            .await;
        assert!(
            location(&reply).contains("flow=reauth&result=ok"),
            "{reply:?}"
        );
        assert_eq!(update(2).await.status, StatusCode::FORBIDDEN);

        // Without the required method the re-authentication stands but is no second factor;
        // an old sign-in is refused.
        let reauth = "/api/v1/auth/oidc/strict/reauth?return_to=%2Fsettings";
        let (url, binding) = rig.begin_signed_in(reauth, &session).await;
        let auth = rig
            .idp
            .authorize(&url, token(&["pwd"], now().unix_timestamp()));
        let reply = rig
            .callback("strict", &auth, Some(&binding), Some(&session))
            .await;
        assert_eq!(
            location(&reply),
            "/login/sso?flow=reauth&result=ok&return_to=%2Fsettings"
        );
        let (url, binding) = rig.begin_signed_in(reauth, &session).await;
        let auth = rig
            .idp
            .authorize(&url, token(&["mfa"], now().unix_timestamp() - 900));
        let reply = rig
            .callback("strict", &auth, Some(&binding), Some(&session))
            .await;
        assert_eq!(location(&reply), error_location("reauth", "token_rejected"));
        assert_eq!(update(2).await.status, StatusCode::FORBIDDEN);

        // Started in one session, it cannot finish in another.
        let (url, binding) = rig.begin_signed_in(reauth, &session).await;
        let auth = rig
            .idp
            .authorize(&url, token(&["mfa"], now().unix_timestamp()));
        let other = rig.password_login(&boss).await;
        let crossed = rig
            .callback("strict", &auth, Some(&binding), Some(&other))
            .await;
        assert_eq!(
            location(&crossed),
            error_location("reauth", "session_mismatch")
        );

        // A fresh provider sign-in with the method restores step-up.
        let (url, binding) = rig.begin_signed_in(reauth, &session).await;
        let auth = rig
            .idp
            .authorize(&url, token(&["mfa"], now().unix_timestamp()));
        assert_eq!(auth.params["prompt"], "login");
        assert_eq!(auth.params["max_age"], "0");
        let reply = rig
            .callback("strict", &auth, Some(&binding), Some(&session))
            .await;
        assert_eq!(
            location(&reply),
            "/login/sso?flow=reauth&result=ok&return_to=%2Fsettings"
        );
        let session = reply.session_cookie().unwrap_or(session);
        let body = with(strict_settings.clone(), &json!({ "version": 2 }));
        let reply = rig
            .send(
                Method::PUT,
                &format!("{PROVIDERS}/{strict}"),
                &[(SESSION_COOKIE, &session)],
                Some(body),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
        assert!(rig.world.app.audit.actions().contains(&"mfa.verify"));
    })
    .await;
}

/// Set `reauthenticated_at` of every session to `minutes` ago.
async fn age_reauthentication(db: &Db, minutes: i64) {
    let at = timestamp(now() - time::Duration::minutes(minutes));
    let sql = "UPDATE sessions SET reauthenticated_at = $1";
    match db {
        Db::Sqlite(p) => {
            sqlx::query(sql).bind(&at).execute(&p.writer).await.unwrap();
        }
        Db::Postgres(p) => {
            sqlx::query(sql).bind(&at).execute(&p.pool).await.unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_account_without_a_password_starts_enrollment_only_after_a_provider_reauth() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db.clone()).await;
        rig.provider(
            "strict",
            "oidc",
            rig.oidc_settings(&json!({ "satisfies_mfa": true, "required_amr": ["mfa"] })),
        )
        .await;
        let sso = rig
            .world
            .app
            .user_with_roles("sso-only", &[USER_ROLE_ID])
            .await;
        let password_session = rig.password_login(&sso).await;
        let linked = rig
            .link("strict", &password_session, claims("sso-sub"))
            .await;
        assert!(location(&linked).contains("result=ok"), "{linked:?}");
        let clear = "UPDATE users SET password_hash = NULL WHERE id = $1";
        match &db {
            Db::Sqlite(p) => {
                sqlx::query(clear)
                    .bind(&sso.0.id)
                    .execute(&p.writer)
                    .await
                    .unwrap();
            }
            Db::Postgres(p) => {
                sqlx::query(clear)
                    .bind(&sso.0.id)
                    .execute(&p.pool)
                    .await
                    .unwrap();
            }
        }
        let token = |auth_time: i64| {
            with(
                claims("sso-sub"),
                &json!({ "amr": ["mfa"], "auth_time": auth_time }),
            )
        };
        let begin = |session: String| {
            let rig = &rig;
            async move {
                rig.send(
                    Method::POST,
                    "/api/v1/me/mfa/totp/begin",
                    &[(SESSION_COOKIE, &session)],
                    Some(json!({})),
                )
                .await
            }
        };

        // A provider sign-in counts as a re-authentication only while it is fresh.
        let session = signed_in(&rig.login("strict", token(now().unix_timestamp())).await);
        age_reauthentication(&db, 6).await;
        let refused = begin(session.clone()).await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{refused:?}");
        assert_eq!(code_of(&refused), "reauth_required");
        assert!(rig.world.app.audit.actions().contains(&"mfa.enroll_begin"));

        let reauth = "/api/v1/auth/oidc/strict/reauth";
        let (url, binding) = rig.begin_signed_in(reauth, &session).await;
        let auth = rig.idp.authorize(&url, token(now().unix_timestamp()));
        let reply = rig
            .callback("strict", &auth, Some(&binding), Some(&session))
            .await;
        let session = reply.session_cookie().unwrap_or(session);
        let enrollment = begin(session.clone()).await;
        assert_eq!(enrollment.status, StatusCode::OK, "{enrollment:?}");

        // The confirmation expires with the five minutes the provider's check allows.
        age_reauthentication(&db, 6).await;
        let expired = begin(session).await;
        assert_eq!(expired.status, StatusCode::FORBIDDEN, "{expired:?}");
        assert_eq!(code_of(&expired), "reauth_required");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fresh_discord_or_spotify_sign_in_lets_an_account_without_a_password_enroll() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db.clone()).await;
        let role = mfa_role(&rig).await;
        let profiles = [
            (
                "discord",
                json!({ "id": "80351110224678912", "username": "dee", "email": "dee@discord.example", "verified": true }),
                "/users/@me",
            ),
            (
                "spotify",
                json!({ "id": "dee-spotify", "display_name": "Dee", "email": "dee@spotify.example" }),
                "/v1/me",
            ),
        ];
        let user = rig
            .world
            .app
            .user_with_roles("dee", &[USER_ROLE_ID, &role])
            .await;
        let password_session = rig.password_login(&user).await;
        for (slug, profile, path) in &profiles {
            rig.provider(slug, slug, rig.oauth_settings(path)).await;
            let link = format!("{IDENTITIES}/{slug}/link");
            let (url, binding) = rig.begin_signed_in(&link, &password_session).await;
            let auth = rig.idp.authorize(&url, profile.clone());
            let linked = rig
                .callback(slug, &auth, Some(&binding), Some(&password_session))
                .await;
            assert!(location(&linked).contains("result=ok"), "{slug}: {linked:?}");
        }
        let clear = "UPDATE users SET password_hash = NULL WHERE id = $1";
        match &db {
            Db::Sqlite(p) => {
                sqlx::query(clear).bind(&user.0.id).execute(&p.writer).await.unwrap();
            }
            Db::Postgres(p) => {
                sqlx::query(clear).bind(&user.0.id).execute(&p.pool).await.unwrap();
            }
        }
        let required = rig
            .as_admin(
                Method::PATCH,
                &format!("{ROLES}/{role}"),
                Some(json!({ "require_mfa": true })),
            )
            .await;
        assert_eq!(required.status, StatusCode::OK, "{required:?}");

        for (slug, profile, _) in profiles {
            let session = signed_in(&rig.login(slug, profile).await);
            assert_eq!(
                code_of(&rig.get(CATALOG, &session).await),
                "mfa_enrollment_required",
                "{slug}"
            );
            let begin = |session: String| {
                let rig = &rig;
                async move {
                    rig.send(
                        Method::POST,
                        "/api/v1/me/mfa/totp/begin",
                        &[(SESSION_COOKIE, &session)],
                        Some(json!({})),
                    )
                    .await
                }
            };
            let enrollment = begin(session.clone()).await;
            assert_eq!(enrollment.status, StatusCode::OK, "{slug}: {enrollment:?}");

            age_reauthentication(&db, 6).await;
            let expired = begin(session.clone()).await;
            assert_eq!(expired.status, StatusCode::FORBIDDEN, "{slug}: {expired:?}");
            assert_eq!(code_of(&expired), "reauth_required", "{slug}");

            let info = rig.get(SESSION, &session).await;
            assert!(info.body["session"]["mfa_verified_at"].is_null(), "{slug}");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_untrusted_provider_reauth_unlocks_enrollment_without_counting_as_a_second_factor() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db.clone()).await;
        rig.provider("plain", "oidc", rig.oidc_settings(&json!({})))
            .await;
        let role = mfa_role(&rig).await;
        let sso = rig
            .world
            .app
            .user_with_roles("sso-plain", &[USER_ROLE_ID, &role])
            .await;
        let password_session = rig.password_login(&sso).await;
        let linked = rig
            .link("plain", &password_session, claims("plain-sub"))
            .await;
        assert!(location(&linked).contains("result=ok"), "{linked:?}");
        let clear = "UPDATE users SET password_hash = NULL WHERE id = $1";
        match &db {
            Db::Sqlite(p) => {
                sqlx::query(clear)
                    .bind(&sso.0.id)
                    .execute(&p.writer)
                    .await
                    .unwrap();
            }
            Db::Postgres(p) => {
                sqlx::query(clear)
                    .bind(&sso.0.id)
                    .execute(&p.pool)
                    .await
                    .unwrap();
            }
        }
        let reply = rig
            .as_admin(
                Method::PATCH,
                &format!("{ROLES}/{role}"),
                Some(json!({ "require_mfa": true })),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{reply:?}");

        let fresh = with(
            claims("plain-sub"),
            &json!({ "amr": ["mfa"], "auth_time": now().unix_timestamp() }),
        );
        let session = signed_in(&rig.login("plain", fresh.clone()).await);
        assert_eq!(
            code_of(&rig.get(CATALOG, &session).await),
            "mfa_enrollment_required"
        );
        let begin = |session: String| {
            let rig = &rig;
            async move {
                rig.send(
                    Method::POST,
                    "/api/v1/me/mfa/totp/begin",
                    &[(SESSION_COOKIE, &session)],
                    Some(json!({})),
                )
                .await
            }
        };
        age_reauthentication(&db, 6).await;
        let refused = begin(session.clone()).await;
        assert_eq!(code_of(&refused), "reauth_required", "{refused:?}");

        let (url, binding) = rig
            .begin_signed_in("/api/v1/auth/oidc/plain/reauth", &session)
            .await;
        assert_eq!(
            rig.idp.authorize(&url, fresh.clone()).params["prompt"],
            "login"
        );
        let auth = rig.idp.authorize(&url, fresh);
        let reply = rig
            .callback("plain", &auth, Some(&binding), Some(&session))
            .await;
        assert!(
            location(&reply).contains("flow=reauth&result=ok"),
            "{reply:?}"
        );
        let session = reply.session_cookie().unwrap_or(session);
        let enrollment = begin(session.clone()).await;
        assert_eq!(enrollment.status, StatusCode::OK, "{enrollment:?}");

        // The provider is not trusted: the session still needs its own second factor.
        let info = rig.get(SESSION, &session).await;
        assert_eq!(info.body["session"]["mfa_satisfied"], false);
        assert!(info.body["session"]["mfa_verified_at"].is_null());
        assert_eq!(
            code_of(&rig.get(CATALOG, &session).await),
            "mfa_enrollment_required"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn credential_changes_need_a_fresh_second_factor() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db.clone()).await;
        let settings = rig.oidc_settings(&json!({}));
        let id = rig.provider("corp", "oidc", settings.clone()).await;
        let root = rig
            .world
            .app
            .user_with_roles("root", &[ADMIN_ROLE_ID])
            .await;
        let session = rig.password_login(&root).await;
        let begun = rig
            .send(
                Method::POST,
                "/api/v1/me/mfa/totp/begin",
                &[(SESSION_COOKIE, &session)],
                Some(json!({ "password": root.1 })),
            )
            .await;
        let secret = begun.body["secret"].as_str().unwrap().to_owned();
        let confirmed = rig
            .send(
                Method::POST,
                "/api/v1/me/mfa/totp/confirm",
                &[(SESSION_COOKIE, &session)],
                Some(json!({ "code": totp(&secret) })),
            )
            .await;
        assert_eq!(confirmed.status, StatusCode::OK, "{confirmed:?}");
        let path = format!("{PROVIDERS}/{id}");
        let put = |body: Value| {
            let (path, session, rig) = (path.clone(), session.clone(), &rig);
            async move {
                rig.send(
                    Method::PUT,
                    &path,
                    &[(SESSION_COOKIE, &session)],
                    Some(body),
                )
                .await
            }
        };

        let reply = put(with(settings.clone(), &json!({ "version": 1 }))).await;
        assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
        age_verification(&db, 11).await;
        for change in [
            json!({ "client_id": "another-client" }),
            json!({ "client_secret": rig.idp.client_secret }),
            json!({ "clear_client_secret": true, "client_secret": null }),
            json!({ "issuer": format!("{}/", rig.idp.base) }),
        ] {
            let body = with(settings.clone(), &with(json!({ "version": 2 }), &change));
            let reply = put(body).await;
            assert_eq!(reply.status, StatusCode::FORBIDDEN, "{change}: {reply:?}");
            assert_eq!(code_of(&reply), "mfa_stepup_required");
        }
        // Trust, sign-in policy and availability changes need it too, without a secret in the
        // request.
        for change in [
            json!({ "satisfies_mfa": true, "required_amr": ["mfa"] }),
            json!({ "required_acr": "gold" }),
            json!({ "enabled": false }),
            json!({ "allow_auto_provision": true }),
        ] {
            let mut body = with(settings.clone(), &with(json!({ "version": 2 }), &change));
            body.as_object_mut().unwrap().remove("client_secret");
            let reply = put(body).await;
            assert_eq!(reply.status, StatusCode::FORBIDDEN, "{change}: {reply:?}");
            assert_eq!(code_of(&reply), "mfa_stepup_required");
        }
        // Settings that are not credentials need no step-up.
        let mut cosmetic = with(
            settings.clone(),
            &json!({ "version": 2, "display_name": "Corp SSO" }),
        );
        cosmetic.as_object_mut().unwrap().remove("client_secret");
        let reply = put(cosmetic).await;
        assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
        assert_eq!(reply.body["client_secret_set"], true);

        let created = rig
            .send(
                Method::POST,
                PROVIDERS,
                &[(SESSION_COOKIE, &session)],
                Some(with(
                    rig.oidc_settings(&json!({})),
                    &json!({ "slug": "new", "kind": "oidc" }),
                )),
            )
            .await;
        assert_eq!(code_of(&created), "mfa_stepup_required");
        let deleted = rig
            .send(Method::DELETE, &path, &[(SESSION_COOKIE, &session)], None)
            .await;
        assert_eq!(code_of(&deleted), "mfa_stepup_required");

        // Every change was audited without the secret and Admins were told.
        let events = rig.world.app.audit.events();
        assert!(events.iter().any(|e| e.action == "auth.provider_update"));
        assert!(
            !events
                .iter()
                .any(|e| format!("{e:?}").contains(&rig.idp.client_secret))
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sso_only_needs_an_admin_sign_in_and_keeps_the_local_form_reachable() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        rig.provider("corp", "oidc", rig.oidc_settings(&json!({})))
            .await;
        let early = rig
            .as_admin(
                Method::PATCH,
                SETTINGS,
                Some(json!({ "auth.sso_only": true })),
            )
            .await;
        assert_eq!(early.status, StatusCode::CONFLICT, "{early:?}");
        assert_eq!(code_of(&early), "sso_only_unverified");
        let listed = rig.send(Method::GET, PUBLIC_PROVIDERS, &[], None).await;
        assert_eq!(listed.status, StatusCode::OK);
        assert_eq!(listed.body["sso_only"], false);
        assert_eq!(listed.body["registration_enabled"], false);
        assert_eq!(listed.body["providers"][0]["slug"], "corp");
        assert!(listed.body["providers"][0].get("client_id").is_none());

        let linked = rig.link("corp", &rig.admin, claims("admin-sub")).await;
        assert!(location(&linked).contains("result=ok"), "{linked:?}");
        let enabled = rig
            .as_admin(
                Method::PATCH,
                SETTINGS,
                Some(json!({ "auth.sso_only": true })),
            )
            .await;
        assert_eq!(enabled.status, StatusCode::OK, "{enabled:?}");
        let listed = rig.send(Method::GET, PUBLIC_PROVIDERS, &[], None).await;
        assert_eq!(listed.body["sso_only"], true);
        assert_eq!(listed.body["registration_enabled"], false);

        let alice = rig
            .world
            .app
            .user_with_roles("alice", &[USER_ROLE_ID])
            .await;
        let form = |local: Option<bool>| {
            let mut body = json!({ "username": alice.0.username, "password": alice.1 });
            if let Some(local) = local {
                body["local"] = json!(local);
            }
            Call::post("/api/v1/auth/login").ip(77).json(body).build()
        };
        for local in [None, Some(false)] {
            let refused = rig.world.app.send(form(local)).await;
            assert_eq!(refused.status, StatusCode::FORBIDDEN, "{refused:?}");
            assert_eq!(code_of(&refused), "sso_only");
        }
        let local = rig.world.app.send(form(Some(true))).await;
        assert_eq!(local.status, StatusCode::OK, "{local:?}");
        // Provider sign-in keeps working.
        signed_in(&rig.login("corp", claims("admin-sub")).await);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_ssrf_guard_refuses_internal_and_metadata_addresses() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        let issuer = |url: &str| rig.oidc_settings(&json!({ "issuer": url }));
        for blocked in [
            "http://169.254.169.254",
            "https://169.254.169.254",
            "https://0.0.0.0",
            "https://100.64.0.1",
            "https://10.0.0.1",
            "https://127.0.0.2",
            "https://[::ffff:127.0.0.1]",
            "https://[fc00::1]",
            "https://[::]",
            "https://[::1]",
            "http://idp.example.com",
            "https://someone@idp.example.com",
            "ftp://idp.example.com",
        ] {
            let reply = rig.create("blocked", "oidc", issuer(blocked)).await;
            assert_eq!(
                reply.status,
                StatusCode::BAD_REQUEST,
                "{blocked}: {reply:?}"
            );
        }
        // Address entries cover only literal addresses: a name that resolves to loopback is
        // refused when the client connects.
        rig.provider("local", "oidc", issuer("https://localhost"))
            .await;
        let start = rig
            .send(Method::GET, "/api/v1/auth/oidc/local/start", &[], None)
            .await;
        assert_eq!(start.status, StatusCode::BAD_GATEWAY, "{start:?}");
        assert_eq!(code_of(&start), "provider_unavailable");

        // Without the allowlist entry the loopback provider is refused as well.
        rig.allow(&[]).await;
        let reply = rig
            .create("corp", "oidc", rig.oidc_settings(&json!({})))
            .await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{reply:?}");
        rig.allow(&["127.0.0.1"]).await;

        // A discovery document that points the key set at the metadata service.
        rig.provider("corp", "oidc", rig.oidc_settings(&json!({})))
            .await;
        let alice = rig
            .world
            .app
            .user_with_roles("alice", &[USER_ROLE_ID])
            .await;
        let session = rig.password_login(&alice).await;
        rig.idp
            .advertise_jwks_uri(Some("http://169.254.169.254/latest/meta-data/".into()));
        // The discovery document is refused before any flow starts.
        let started = rig
            .send(
                Method::POST,
                &format!("{IDENTITIES}/corp/link"),
                &[(SESSION_COOKIE, &session)],
                None,
            )
            .await;
        assert_eq!(started.status, StatusCode::BAD_GATEWAY, "{started:?}");
        assert_eq!(code_of(&started), "provider_unavailable");
        assert_eq!(rig.get(IDENTITIES, &session).await.body, json!([]));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn identity_routes_follow_their_policies() {
    use Relation::{Own, Unknown};
    use StatusCode as S;
    use Who::{Admin, Anonymous, Disabled, Named, Operator, Owner};
    const START: &str = "/api/v1/auth/oidc/corp/start";
    const START_UNKNOWN: &str = "/api/v1/auth/oidc/nope/start";
    const CALLBACK: &str = "/api/v1/auth/oidc/corp/callback";
    const REAUTH_UNKNOWN: &str = "/api/v1/auth/oidc/nope/reauth";
    const LINK_UNKNOWN: &str = "/api/v1/me/identities/nope/link";
    with_each_backend(|db, _| {
        Box::pin(async move {
            let mut rig = Rig::new(db).await;
            rig.world
                .add_user("setmgr", &[USER_ROLE_ID], &[Verb::SettingsManage])
                .await;
            let corp = rig
                .provider("corp", "oidc", rig.oidc_settings(&json!({})))
                .await;
            let doomed = rig
                .provider("doomed", "oidc", rig.oidc_settings(&json!({})))
                .await;
            let alice = rig
                .world
                .app
                .user_with_roles("alice", &[USER_ROLE_ID])
                .await;
            let session = rig.password_login(&alice).await;
            rig.link("corp", &session, claims("alice-sub")).await;
            let link_id = rig.get(IDENTITIES, &session).await.body[0]["id"]
                .as_str()
                .unwrap()
                .to_owned();

            let leak = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
            let one = leak(format!("{PROVIDERS}/{corp}"));
            let gone = leak(format!("{PROVIDERS}/{doomed}"));
            let unknown = leak(format!("{PROVIDERS}/{}", gw_db::new_id()));
            let alices_link = leak(format!("{IDENTITIES}/{link_id}"));
            let unknown_link = leak(format!("{IDENTITIES}/{}", gw_db::new_id()));
            let create = |ctx: &authz::Ctx| {
                json!({
                    "slug": format!("p-{}", ctx.unique),
                    "kind": "oidc",
                    "display_name": "P",
                    "issuer": "https://idp.example.com",
                    "client_id": "client",
                })
            };
            let update = |_: &authz::Ctx| {
                json!({
                    "version": 1,
                    "display_name": "Renamed",
                    "issuer": "https://idp.example.com",
                    "client_id": "client",
                })
            };
            let rows = [
                case(Method::GET, PUBLIC_PROVIDERS, Anonymous, Own, S::OK),
                case(Method::GET, PUBLIC_PROVIDERS, Owner, Own, S::OK),
                case(Method::GET, START, Anonymous, Own, S::SEE_OTHER),
                case(Method::GET, START_UNKNOWN, Anonymous, Unknown, S::NOT_FOUND),
                case(Method::GET, CALLBACK, Anonymous, Own, S::BAD_REQUEST),
                case(
                    Method::POST,
                    REAUTH_UNKNOWN,
                    Anonymous,
                    Unknown,
                    S::UNAUTHORIZED,
                ),
                case(
                    Method::POST,
                    REAUTH_UNKNOWN,
                    Disabled,
                    Unknown,
                    S::UNAUTHORIZED,
                ),
                case(Method::POST, REAUTH_UNKNOWN, Owner, Unknown, S::NOT_FOUND),
                case(Method::GET, IDENTITIES, Anonymous, Own, S::UNAUTHORIZED),
                case(Method::GET, IDENTITIES, Disabled, Own, S::UNAUTHORIZED),
                case(Method::GET, IDENTITIES, Owner, Own, S::OK),
                case(
                    Method::POST,
                    LINK_UNKNOWN,
                    Anonymous,
                    Unknown,
                    S::UNAUTHORIZED,
                ),
                case(Method::POST, LINK_UNKNOWN, Owner, Unknown, S::NOT_FOUND),
                case(
                    Method::DELETE,
                    unknown_link,
                    Anonymous,
                    Unknown,
                    S::UNAUTHORIZED,
                ),
                case(Method::DELETE, unknown_link, Owner, Unknown, S::NOT_FOUND),
                case(Method::DELETE, alices_link, Owner, Own, S::NOT_FOUND),
                case(Method::GET, PROVIDERS, Anonymous, Own, S::UNAUTHORIZED),
                case(Method::GET, PROVIDERS, Owner, Own, S::FORBIDDEN),
                case(Method::GET, PROVIDERS, Operator, Own, S::FORBIDDEN),
                case(Method::GET, PROVIDERS, Named("setmgr"), Own, S::FORBIDDEN),
                case(Method::GET, PROVIDERS, Admin, Own, S::OK),
                case(Method::POST, PROVIDERS, Anonymous, Own, S::UNAUTHORIZED),
                case(Method::POST, PROVIDERS, Named("setmgr"), Own, S::FORBIDDEN).with_body(create),
                case(Method::POST, PROVIDERS, Admin, Own, S::CREATED).with_body(create),
                case(Method::GET, one, Anonymous, Own, S::UNAUTHORIZED),
                case(Method::GET, one, Owner, Own, S::FORBIDDEN),
                case(Method::GET, one, Named("setmgr"), Own, S::FORBIDDEN),
                case(Method::GET, one, Admin, Own, S::OK),
                case(Method::GET, unknown, Admin, Unknown, S::NOT_FOUND),
                case(Method::PUT, one, Anonymous, Own, S::UNAUTHORIZED),
                case(Method::PUT, one, Named("setmgr"), Own, S::FORBIDDEN).with_body(update),
                case(Method::PUT, unknown, Admin, Unknown, S::NOT_FOUND).with_body(update),
                case(Method::PUT, one, Admin, Own, S::OK).with_body(update),
                case(Method::DELETE, gone, Anonymous, Own, S::UNAUTHORIZED),
                case(Method::DELETE, gone, Named("setmgr"), Own, S::FORBIDDEN),
                case(Method::DELETE, unknown, Admin, Unknown, S::NOT_FOUND),
                case(Method::DELETE, gone, Admin, Own, S::NO_CONTENT),
            ];
            authz_cases(&rig.world, &rows).await;

            // The owner of the link may remove it while a password remains.
            let removed = rig
                .send(
                    Method::DELETE,
                    alices_link,
                    &[(SESSION_COOKIE, &session)],
                    None,
                )
                .await;
            assert_eq!(removed.status, StatusCode::NO_CONTENT, "{removed:?}");
            assert!(
                rig.world
                    .app
                    .audit
                    .actions()
                    .contains(&"auth.identity_unlink")
            );
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn vouching_for_mfa_needs_a_claim_to_check() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        let bare = rig.oidc_settings(&json!({ "satisfies_mfa": true }));
        let refused = rig.create("bare", "oidc", bare.clone()).await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{refused:?}");
        assert_eq!(code_of(&refused), "validation");
        let blank = rig.oidc_settings(
            &json!({ "satisfies_mfa": true, "required_amr": [], "required_acr": "  " }),
        );
        let refused = rig.create("blank", "oidc", blank).await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{refused:?}");

        let id = rig
            .provider("corp", "oidc", rig.oidc_settings(&json!({})))
            .await;
        let refused = rig
            .as_admin(
                Method::PUT,
                &format!("{PROVIDERS}/{id}"),
                Some(with(bare, &json!({ "version": 1 }))),
            )
            .await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{refused:?}");
        assert_eq!(code_of(&refused), "validation");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn discovery_endpoints_must_be_https_or_allowlisted_http() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        rig.provider("corp", "oidc", rig.oidc_settings(&json!({})))
            .await;
        for endpoint in [
            "javascript:alert(1)",
            "data:text/html,x",
            "http://idp.example.com/authorize",
        ] {
            rig.idp
                .advertise_authorization_endpoint(Some(endpoint.to_owned()));
            let start = rig
                .send(Method::GET, "/api/v1/auth/oidc/corp/start", &[], None)
                .await;
            assert_eq!(
                start.status,
                StatusCode::BAD_GATEWAY,
                "{endpoint}: {start:?}"
            );
            assert_eq!(code_of(&start), "provider_unavailable", "{endpoint}");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_token_request_is_never_redirected() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        rig.provider("corp", "oidc", rig.oidc_settings(&json!({})))
            .await;
        let (url, binding) = rig.begin("corp", None).await;
        let auth = rig.idp.authorize(&url, claims("alice-sub"));
        rig.idp.redirect_token_requests(true);
        let reply = rig.callback("corp", &auth, Some(&binding), None).await;
        assert_eq!(reply.status, StatusCode::SEE_OTHER, "{reply:?}");
        assert!(location(&reply).contains("result=error"), "{reply:?}");
        assert_eq!(rig.idp.token_calls(), 1);
        assert_eq!(rig.idp.redirected_calls(), 0, "the body was sent again");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_provider_picture_that_cannot_be_fetched_safely_never_blocks_the_sign_in() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        rig.provider(
            "corp",
            "oidc",
            rig.oidc_settings(&json!({ "allow_auto_provision": true })),
        )
        .await;
        // Plain http and an internal address are both refused before any request leaves; the
        // account is created and has no avatar.
        for (sub, picture) in [
            ("pic-1", "http://idp.example/me.png"),
            ("pic-2", "https://127.0.0.1/me.png"),
            ("pic-3", "https://169.254.169.254/latest/meta-data"),
        ] {
            let claims = with(claims(sub), &json!({ "picture": picture }));
            let session = signed_in(&rig.login("corp", claims).await);
            let preferences = rig.get("/api/v1/me/preferences", &session).await;
            assert_eq!(preferences.status, StatusCode::OK, "{preferences:?}");
            assert_eq!(preferences.body["avatar_etag"], Value::Null, "{sub}");
        }
    })
    .await;
}
