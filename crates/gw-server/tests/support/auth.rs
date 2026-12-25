//! Shared set-up for authentication tests: an app on a migrated database, seeded accounts
//! with runtime-generated passwords, and request helpers that carry a client address.
//!
//! Declared once in `tests/it/main.rs` as `auth_support`; modules import it with
//! `use crate::auth_support;`.
#![allow(dead_code, unreachable_pub, clippy::unwrap_used, clippy::expect_used)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use gw_common::net::{Lookup, LookupFuture, NetClientBuilder, SharedAllowlist};
use gw_db::Db;
use gw_db::repo::roles::{ADMIN_ROLE_ID, RoleRepo, SqlRoleRepo};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_server::app::{AppState, build_router};
use gw_server::audit::{AuditEvent, AuditSink};
use gw_server::auth::{OpaqueToken, now, timestamp};
use gw_server::catalogue::images::GameImages;
use gw_server::catalogue::images::fetch::ImageFetcher;
use gw_server::catalogue::steam::client::{SteamClient, SteamEndpoints};
use gw_server::config::ServerConfig;
use secrecy::SecretString;
use serde_json::Value;
use tower::ServiceExt;

/// Audit sink that keeps every event for assertions.
#[derive(Debug, Default)]
pub struct RecordingSink(pub Mutex<Vec<AuditEvent>>);

impl AuditSink for RecordingSink {
    fn record(&self, event: AuditEvent) {
        self.0.lock().unwrap().push(event);
    }
}

impl RecordingSink {
    pub fn actions(&self) -> Vec<&'static str> {
        self.0.lock().unwrap().iter().map(|e| e.action).collect()
    }

    pub fn events(&self) -> Vec<AuditEvent> {
        self.0.lock().unwrap().clone()
    }
}

/// A fresh random password, never a literal.
pub fn password() -> String {
    OpaqueToken::generate().unwrap().to_hex().to_string()
}

/// A name service without answers, so nothing a test forgot to stub leaves the machine.
#[derive(Debug, Clone, Copy)]
pub struct NoNames;

impl Lookup for NoNames {
    fn lookup(&self, _host: &str) -> LookupFuture {
        Box::pin(async { Err(std::io::Error::other("tests have no network")) })
    }
}

/// Game images below `dir` that cannot reach any host.
pub fn offline_images(dir: &std::path::Path) -> GameImages {
    let lookup: Arc<dyn Lookup> = Arc::new(NoNames);
    let net = NetClientBuilder::new(SharedAllowlist::default())
        .lookup(Arc::clone(&lookup))
        .build()
        .unwrap();
    let steam = SteamClient::with_net(net, SteamEndpoints::default());
    GameImages::new(dir).with_network(ImageFetcher::for_tests(&lookup, None), Arc::new(steam))
}

/// Config with cheap hashing for tests and the data directory in `dir`.
pub fn test_config(dir: &std::path::Path) -> ServerConfig {
    let mut config = ServerConfig::default();
    config.paths.data_dir = dir.to_path_buf();
    config.security.password_memory_kib = 1024;
    config.security.password_iterations = 1;
    config
}

/// An application under test.
pub struct TestApp {
    pub state: AppState,
    pub db: Db,
    pub audit: Arc<RecordingSink>,
    pub dir: tempfile::TempDir,
}

impl TestApp {
    pub fn new(db: Db) -> Self {
        Self::with_config(db, |_| {})
    }

    pub fn with_config(db: Db, adjust: impl FnOnce(&mut ServerConfig)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut config = test_config(dir.path());
        adjust(&mut config);
        let audit = Arc::new(RecordingSink::default());
        let mut state = AppState::new(config)
            .with_db(db.clone())
            .with_audit(audit.clone());
        state.game_images = Arc::new(offline_images(dir.path()));
        Self {
            state,
            db,
            audit,
            dir,
        }
    }

    pub fn router(&self) -> Router {
        build_router(self.state.clone())
    }

    /// Create an account directly in the database, holding the Admin role when `admin`;
    /// returns it and its password.
    pub async fn user(&self, username: &str, admin: bool) -> (UserRow, String) {
        let roles: &[&str] = if admin { &[ADMIN_ROLE_ID] } else { &[] };
        self.user_with_roles(username, roles).await
    }

    /// Create an account directly in the database holding `roles`; returns it and its
    /// password.
    pub async fn user_with_roles(&self, username: &str, roles: &[&str]) -> (UserRow, String) {
        let password = password();
        let hash = self
            .state
            .auth
            .passwords
            .hash(&SecretString::from(password.as_str()))
            .await
            .unwrap();
        let at = timestamp(now());
        let row = UserRow {
            id: gw_db::new_id(),
            username: username.to_owned(),
            email: Some(format!("{username}@example.com")),
            email_verified_at: None,
            display_name: username.to_owned(),
            kind: UserKind::User,
            disabled: false,
            password_hash: Some(hash),
            created_at: at.clone(),
            updated_at: at.clone(),
        };
        let (repo, role_repo, insert) = (
            SqlUserRepo::new(self.db.clone()),
            SqlRoleRepo::new(self.db.clone()),
            row.clone(),
        );
        let roles: Vec<String> = roles.iter().map(|r| (*r).to_owned()).collect();
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    repo.create_in(tx, &insert).await?;
                    for role in &roles {
                        role_repo.assign_in(tx, &insert.id, role, &at).await?;
                    }
                    Ok(())
                })
            })
            .await
            .unwrap();
        (row, password)
    }

    pub async fn send(&self, request: Request<Body>) -> Reply {
        let response = self.router().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Reply {
            status,
            headers,
            body,
        }
    }

    /// Sign in from `ip`; returns the reply and the session cookie value.
    pub async fn login(&self, username: &str, password: &str, ip: u8) -> (Reply, Option<String>) {
        let reply = self
            .send(
                Call::post("/api/v1/auth/login")
                    .ip(ip)
                    .json(serde_json::json!({ "username": username, "password": password }))
                    .build(),
            )
            .await;
        let cookie = reply.session_cookie();
        (reply, cookie)
    }

    /// `GET /api/v1/session` status with `cookie`.
    pub async fn session_status(&self, cookie: &str) -> StatusCode {
        self.send(Call::get("/api/v1/session").cookie(cookie).build())
            .await
            .status
    }
}

/// A response with its body parsed as JSON (or `Null`).
#[derive(Debug)]
pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Value,
}

impl Reply {
    /// Value of the session cookie set by this response, if any (empty when cleared).
    pub fn session_cookie(&self) -> Option<String> {
        self.headers
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find_map(|v| {
                let (pair, _) = v.split_once(';')?;
                let (name, value) = pair.split_once('=')?;
                name.ends_with("gw_session").then(|| value.to_owned())
            })
    }
}

/// Request builder: adds the CSRF header and a client address by default.
pub struct Call {
    method: Method,
    uri: String,
    ip: IpAddr,
    cookie: Option<String>,
    bearer: Option<String>,
    body: Option<Value>,
    csrf: bool,
}

impl Call {
    pub fn new(method: Method, uri: &str) -> Self {
        Self {
            method,
            uri: uri.to_owned(),
            ip: IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)),
            cookie: None,
            bearer: None,
            body: None,
            csrf: true,
        }
    }

    pub fn get(uri: &str) -> Self {
        Self::new(Method::GET, uri)
    }

    pub fn post(uri: &str) -> Self {
        Self::new(Method::POST, uri)
    }

    pub fn delete(uri: &str) -> Self {
        Self::new(Method::DELETE, uri)
    }

    /// Client address `192.0.2.<last>`.
    pub fn ip(mut self, last: u8) -> Self {
        self.ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, last));
        self
    }

    pub fn ip_addr(mut self, ip: IpAddr) -> Self {
        self.ip = ip;
        self
    }

    pub fn cookie(mut self, value: &str) -> Self {
        self.cookie = Some(value.to_owned());
        self
    }

    /// Authenticate with an API token in `Authorization: Bearer`.
    pub fn bearer(mut self, token: &str) -> Self {
        self.bearer = Some(token.to_owned());
        self
    }

    pub fn json(mut self, body: Value) -> Self {
        self.body = Some(body);
        self
    }

    pub fn without_csrf(mut self) -> Self {
        self.csrf = false;
        self
    }

    pub fn build(self) -> Request<Body> {
        let mut builder = Request::builder().method(self.method).uri(&self.uri);
        if self.csrf {
            builder = builder.header("x-gw-csrf", "1");
        }
        if let Some(cookie) = &self.cookie {
            builder = builder.header(header::COOKIE, format!("__Host-gw_session={cookie}"));
        }
        if let Some(token) = &self.bearer {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let body = match &self.body {
            Some(json) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(json.to_string())
            }
            None => Body::empty(),
        };
        let mut request = builder.body(body).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(self.ip, 40000)));
        request
    }
}

/// Run `UPDATE sessions SET <column> = <value>` on every session, on either backend.
pub async fn set_all_sessions(db: &Db, column: &'static str, value: &str) {
    let (sqlite, pg) = match column {
        "last_seen_at" => (
            "UPDATE sessions SET last_seen_at = ?",
            "UPDATE sessions SET last_seen_at = $1",
        ),
        "absolute_expiry" => (
            "UPDATE sessions SET absolute_expiry = ?",
            "UPDATE sessions SET absolute_expiry = $1",
        ),
        other => panic!("unsupported column {other}"),
    };
    match db {
        Db::Sqlite(p) => {
            sqlx::query(sqlite)
                .bind(value)
                .execute(&p.writer)
                .await
                .unwrap();
        }
        Db::Postgres(p) => {
            sqlx::query(pg).bind(value).execute(&p.pool).await.unwrap();
        }
    }
}

/// Every stored session as `(id_hash, user_id, ip, user_agent)`.
pub async fn all_sessions(db: &Db) -> Vec<(Vec<u8>, String, Option<String>, Option<String>)> {
    let sql = "SELECT id_hash, user_id, ip, user_agent FROM sessions";
    match db {
        Db::Sqlite(p) => sqlx::query_as(sql).fetch_all(&p.reader).await.unwrap(),
        Db::Postgres(p) => sqlx::query_as(sql).fetch_all(&p.pool).await.unwrap(),
    }
}
