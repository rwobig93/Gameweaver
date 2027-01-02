//! Shared table-driven authorization test helper.
//!
//! A seeded [`World`] (an Admin, an Operator, an owner, one account per entity level, an
//! unrelated account, a disabled account, a service account and a Woven host; hosts, servers
//! and profiles) and a runner, [`authz_cases`], that sends one request per [`Case`] and checks
//! the status: allow, deny (403), hidden (404) or anonymous (401).
//!
//! Declared once in `tests/it/main.rs` next to the auth support and the gw-db harness; modules
//! import it with `use crate::authz::{World, authz_cases, case};`.
#![allow(dead_code, unreachable_pub, clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::api_tokens::{ApiTokenRepo, ApiTokenRow, SqlApiTokenRepo};
use gw_db::repo::grants::{GLOBAL_SCOPE, GrantPrincipal, GrantRepo, GrantRow, SqlGrantRepo};
use gw_db::repo::roles::{
    ADMIN_ROLE_ID, OPERATOR_ROLE_ID, RoleRepo, RoleRow, SqlRoleRepo, USER_ROLE_ID, VIEWER_ROLE_ID,
};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_server::auth::session::{ClientInfo, Sessions};
use gw_server::auth::tokens::TokenSecret;
use gw_server::auth::{now, timestamp};
use gw_server::client_ip::ClientIp;
use gw_server::config::ServerConfig;
use gw_server::rbac::catalog::{Level, Verb};
use gw_server::rbac::manage::owner_row;
use gw_server::rbac::scope::{EntityLookup, LookupFuture, Scope, ScopeKind};
use serde_json::Value;

use crate::auth_support::{Call, TestApp};

/// Entities of one kind known to the test world.
#[derive(Debug, Default)]
pub struct StaticEntities {
    kind: Option<ScopeKind>,
    items: HashMap<String, Option<String>>,
}

impl StaticEntities {
    /// Entities of `kind`, each with the host it lives on.
    pub fn new(kind: ScopeKind, items: &[(&str, Option<&str>)]) -> Self {
        Self {
            kind: Some(kind),
            items: items
                .iter()
                .map(|(id, host)| ((*id).to_owned(), host.map(str::to_owned)))
                .collect(),
        }
    }
}

impl EntityLookup for StaticEntities {
    fn find<'a>(&'a self, id: &'a str) -> LookupFuture<'a> {
        let found = self.kind.and_then(|kind| {
            self.items.get(id).map(|host| {
                let scope = Scope::new(kind, id);
                match host {
                    Some(host) => scope.on_host(host.clone()),
                    None => scope,
                }
            })
        });
        Box::pin(async move { Ok(found) })
    }
}

/// Ids of the seeded entities: `own` belongs to the owner and carries the level grants,
/// `other` belongs to another owner.
#[derive(Debug, Clone)]
pub struct Entities {
    pub host_own: String,
    pub host_other: String,
    pub server_own: String,
    pub server_other: String,
    pub profile_own: String,
    pub profile_other: String,
}

/// Who sends the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    /// No credentials.
    Anonymous,
    /// Holds the Admin role.
    Admin,
    /// Holds the Operator role.
    Operator,
    /// Holds the User role and owns the `own` host, server and profile.
    Owner,
    /// Holds the User role and this level on the `own` server (and profile, when the level
    /// applies to profiles).
    Granted(Level),
    /// Holds the User role and nothing else.
    Unrelated,
    /// Holds the User role but is disabled; its session is refused.
    Disabled,
    /// A service account holding the Viewer role. It has no browser session and sends an
    /// API token scoped to every Viewer verb (`World::service_token`).
    ServiceAccount,
    /// A Woven host. It never uses the user API, so it sends no credentials here.
    Woven,
    /// An account added with [`World::add_user`].
    Named(&'static str),
}

/// Which entity the route's placeholders address, from the caller's point of view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation {
    /// No placeholder, or the caller's own account and the `own` entities.
    Own,
    /// Another existing account and the `other` entities.
    Other,
    /// Ids that do not exist.
    Unknown,
}

/// Values substituted for the placeholders of one case and passed to its body builder.
///
/// | placeholder | `Own` | `Other` | `Unknown` |
/// | --- | --- | --- | --- |
/// | `{user}` | the caller | a fresh member account | random id |
/// | `{role}` | a fresh custom role | the built-in Viewer role | random id |
/// | `{grant}` | a fresh View grant on the `own` server | a fresh View grant on the `other` server | random id |
/// | `{server}`, `{host}`, `{profile}` | the `own` entity | the `other` entity | random id |
/// | `{service}` | the service account | a fresh member account (not a service account) | random id |
/// | `{token}` | a fresh token of `{service}` when the route has one, else of the caller | a fresh token of the member | random token id |
#[derive(Debug, Clone)]
pub struct Ctx {
    pub user: String,
    pub role: String,
    pub grant: String,
    pub server: String,
    pub host: String,
    pub profile: String,
    pub service: String,
    pub token: String,
    /// A fresh member account, for bodies that name a grantee.
    pub member: String,
    /// The caller's account and password, when it has one.
    pub caller: Option<(UserRow, String)>,
    /// A unique suffix for names created by the case.
    pub unique: String,
}

/// One row: the route template, the caller, the relation and the expected status.
#[derive(Clone)]
pub struct Case {
    pub route: (Method, &'static str),
    pub principal: Who,
    pub relation: Relation,
    pub expect: StatusCode,
    /// JSON body built from the resolved values, for routes that take one.
    pub body: Option<fn(&Ctx) -> Value>,
}

impl std::fmt::Debug for Case {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} {} as {:?} ({:?}) expecting {}",
            self.route.0, self.route.1, self.principal, self.relation, self.expect
        )
    }
}

/// A row without a body.
pub const fn case(
    method: Method,
    path: &'static str,
    principal: Who,
    relation: Relation,
    expect: StatusCode,
) -> Case {
    Case {
        route: (method, path),
        principal,
        relation,
        expect,
        body: None,
    }
}

impl Case {
    /// The same row with a JSON body.
    #[must_use]
    pub fn with_body(mut self, body: fn(&Ctx) -> Value) -> Self {
        self.body = Some(body);
        self
    }
}

/// The seeded application.
pub struct World {
    pub app: TestApp,
    pub entities: Entities,
    pub admin: (UserRow, String),
    pub operator: (UserRow, String),
    pub owner: (UserRow, String),
    pub other_owner: (UserRow, String),
    pub unrelated: (UserRow, String),
    pub disabled: (UserRow, String),
    pub service: UserRow,
    /// API token of the service account, scoped to every verb of its Viewer role.
    pub service_token: String,
    pub levels: BTreeMap<Level, (UserRow, String)>,
    pub named: HashMap<&'static str, (UserRow, String)>,
    /// The Woven principal's host.
    pub woven_host: String,
}

fn random_id() -> String {
    gw_db::new_id()
}

impl World {
    /// Seed the world on a migrated database.
    pub async fn new(db: Db) -> Self {
        Self::with_config(db, |_| {}).await
    }

    /// Seed the world on a migrated database, with `adjust` applied to the test configuration.
    pub async fn with_config(db: Db, adjust: impl FnOnce(&mut ServerConfig)) -> Self {
        let app = TestApp::with_config(db.clone(), adjust);
        let entities = Entities {
            host_own: random_id(),
            host_other: random_id(),
            server_own: random_id(),
            server_other: random_id(),
            profile_own: random_id(),
            profile_other: random_id(),
        };
        let lookups = &app.state.rbac.entities;
        lookups.register(
            ScopeKind::Host,
            Arc::new(StaticEntities::new(
                ScopeKind::Host,
                &[(&entities.host_own, None), (&entities.host_other, None)],
            )),
        );
        lookups.register(
            ScopeKind::Server,
            Arc::new(StaticEntities::new(
                ScopeKind::Server,
                &[
                    (&entities.server_own, Some(&entities.host_own)),
                    (&entities.server_other, Some(&entities.host_other)),
                ],
            )),
        );
        lookups.register(
            ScopeKind::Profile,
            Arc::new(StaticEntities::new(
                ScopeKind::Profile,
                &[
                    (&entities.profile_own, None),
                    (&entities.profile_other, None),
                ],
            )),
        );

        let admin = app.user("w-admin", true).await;
        let operator = app.user_with_roles("w-operator", &[OPERATOR_ROLE_ID]).await;
        let owner = app.user_with_roles("w-owner", &[USER_ROLE_ID]).await;
        let other_owner = app.user_with_roles("w-other-owner", &[USER_ROLE_ID]).await;
        let unrelated = app.user_with_roles("w-unrelated", &[USER_ROLE_ID]).await;
        let disabled = app.user_with_roles("w-disabled", &[USER_ROLE_ID]).await;
        let service = create_service_account(&db, "w-service").await;
        let (_, service_token) = mint_token(
            &db,
            &service.id,
            &["host.view", "game.view", "profile.view", "server.view"],
        )
        .await;

        for (kind, own, other) in [
            (ScopeKind::Host, &entities.host_own, &entities.host_other),
            (
                ScopeKind::Server,
                &entities.server_own,
                &entities.server_other,
            ),
            (
                ScopeKind::Profile,
                &entities.profile_own,
                &entities.profile_other,
            ),
        ] {
            set_owner(&db, &Scope::new(kind, own.clone()), &owner.0.id).await;
            set_owner(&db, &Scope::new(kind, other.clone()), &other_owner.0.id).await;
        }
        let mut levels = BTreeMap::new();
        for level in Level::ALL {
            let name = format!("w-level-{}", level.as_str());
            let account = app.user_with_roles(&name, &[USER_ROLE_ID]).await;
            for (kind, id) in [
                (ScopeKind::Server, &entities.server_own),
                (ScopeKind::Profile, &entities.profile_own),
            ] {
                if !level.verbs_at(kind).is_empty() {
                    insert_grant(
                        &db,
                        GrantPrincipal::User(account.0.id.clone()),
                        &level.stored(),
                        kind.as_str(),
                        id,
                    )
                    .await;
                }
            }
            levels.insert(*level, account);
        }
        let (users, id) = (SqlUserRepo::new(db.clone()), disabled.0.id.clone());
        db.tx(move |tx| {
            Box::pin(async move {
                users
                    .set_disabled_in(tx, &id, true, "2026-01-01T00:00:00.000Z")
                    .await?;
                users
                    .claim_setup_in(tx, &id, "2026-01-01T00:00:00.000Z")
                    .await
            })
        })
        .await
        .unwrap();

        Self {
            app,
            woven_host: entities.host_own.clone(),
            entities,
            admin,
            operator,
            owner,
            other_owner,
            unrelated,
            disabled,
            service,
            service_token,
            levels,
            named: HashMap::new(),
        }
    }

    pub fn db(&self) -> &Db {
        &self.app.db
    }

    /// Add an account holding `roles` and the global `verbs`, usable as [`Who::Named`].
    pub async fn add_user(
        &mut self,
        name: &'static str,
        roles: &[&str],
        verbs: &[Verb],
    ) -> (UserRow, String) {
        let account = self.app.user_with_roles(name, roles).await;
        for verb in verbs {
            insert_grant(
                self.db(),
                GrantPrincipal::User(account.0.id.clone()),
                verb.as_str(),
                GLOBAL_SCOPE,
                "",
            )
            .await;
        }
        self.named.insert(name, account.clone());
        account
    }

    /// The account and password of `who`, when it is an account with a password.
    pub fn account(&self, who: Who) -> Option<&(UserRow, String)> {
        match who {
            Who::Admin => Some(&self.admin),
            Who::Operator => Some(&self.operator),
            Who::Owner => Some(&self.owner),
            Who::Granted(level) => self.levels.get(&level),
            Who::Unrelated => Some(&self.unrelated),
            Who::Disabled => Some(&self.disabled),
            Who::Named(name) => self.named.get(name),
            Who::Anonymous | Who::ServiceAccount | Who::Woven => None,
        }
    }

    /// A fresh browser session for `who`; `None` for principals without one.
    pub async fn session_for(&self, who: Who) -> Option<String> {
        let (user, _) = self.account(who)?;
        let addr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 200));
        let client = ClientInfo::new(
            ClientIp {
                addr,
                peer: addr,
                forwarded_header_present: false,
                proxy_misconfigured: false,
            },
            &axum::http::HeaderMap::new(),
        );
        let issued = Sessions::new(&self.app.db, &self.app.state.auth)
            .create(user, &client)
            .await
            .unwrap();
        Some(issued.token.to_hex().to_string())
    }

    /// Create a fresh member account; returns its id.
    pub async fn fresh_member(&self) -> String {
        let name = format!("m-{}", &random_id().replace('-', "")[20..]);
        self.app.user_with_roles(&name, &[USER_ROLE_ID]).await.0.id
    }

    /// Create a fresh custom role granting `server.view`; returns its id.
    pub async fn fresh_role(&self) -> String {
        let at = timestamp(now());
        let row = RoleRow {
            id: random_id(),
            name: format!("r-{}", &random_id().replace('-', "")[20..]),
            description: String::new(),
            builtin: false,
            require_mfa: false,
            version: 1,
            created_at: at.clone(),
            updated_at: at,
        };
        let (repo, insert) = (SqlRoleRepo::new(self.db().clone()), row.clone());
        self.db()
            .tx(move |tx| {
                Box::pin(async move {
                    repo.create_in(tx, &insert).await?;
                    repo.set_verbs_in(tx, &insert.id, &["server.view".to_owned()])
                        .await
                })
            })
            .await
            .unwrap();
        row.id
    }

    async fn resolve(&self, case: &Case) -> Ctx {
        let template = case.route.1;
        let caller = self.account(case.principal).cloned();
        let caller_id = match case.principal {
            Who::ServiceAccount => Some(self.service.id.clone()),
            _ => caller.as_ref().map(|(u, _)| u.id.clone()),
        };
        let needs = |p: &str| template.contains(p);
        let member = self.fresh_member().await;
        let (service, token) = match case.relation {
            Relation::Own => {
                let owner = if needs("{service}") {
                    Some(self.service.id.clone())
                } else {
                    caller_id.clone()
                };
                let token = match owner.filter(|_| needs("{token}")) {
                    Some(owner) => mint_token(self.db(), &owner, &["game.view"]).await.0,
                    None => random_token_id(),
                };
                (self.service.id.clone(), token)
            }
            Relation::Other => {
                let token = if needs("{token}") {
                    mint_token(self.db(), &member, &["game.view"]).await.0
                } else {
                    random_token_id()
                };
                (member.clone(), token)
            }
            Relation::Unknown => (random_id(), random_token_id()),
        };
        let (user, role, grant, server, host, profile) = match case.relation {
            Relation::Own => (
                caller_id.clone().unwrap_or_else(random_id),
                if needs("{role}") {
                    self.fresh_role().await
                } else {
                    random_id()
                },
                if needs("{grant}") {
                    self.fresh_grant(&self.entities.server_own).await
                } else {
                    random_id()
                },
                self.entities.server_own.clone(),
                self.entities.host_own.clone(),
                self.entities.profile_own.clone(),
            ),
            Relation::Other => (
                member.clone(),
                VIEWER_ROLE_ID.to_owned(),
                if needs("{grant}") {
                    self.fresh_grant(&self.entities.server_other).await
                } else {
                    random_id()
                },
                self.entities.server_other.clone(),
                self.entities.host_other.clone(),
                self.entities.profile_other.clone(),
            ),
            Relation::Unknown => (
                random_id(),
                random_id(),
                random_id(),
                random_id(),
                random_id(),
                random_id(),
            ),
        };
        Ctx {
            user,
            role,
            grant,
            server,
            host,
            profile,
            service,
            token,
            member,
            caller,
            unique: random_id().replace('-', "")[16..].to_owned(),
        }
    }

    async fn fresh_grant(&self, server: &str) -> String {
        let member = self.fresh_member().await;
        insert_grant(
            self.db(),
            GrantPrincipal::User(member),
            &Level::View.stored(),
            ScopeKind::Server.as_str(),
            server,
        )
        .await
    }

    /// Send one case and return the status and body.
    pub async fn send(&self, case: &Case, index: usize) -> (StatusCode, Value) {
        let ctx = self.resolve(case).await;
        let path = case
            .route
            .1
            .replace("{user}", &ctx.user)
            .replace("{role}", &ctx.role)
            .replace("{grant}", &ctx.grant)
            .replace("{server}", &ctx.server)
            .replace("{host}", &ctx.host)
            .replace("{profile}", &ctx.profile)
            .replace("{service}", &ctx.service)
            .replace("{token}", &ctx.token);
        let index = u32::try_from(index).unwrap();
        let ip = IpAddr::V4(Ipv4Addr::from(0x0a00_0000 + index + 1));
        let mut call = Call::new(case.route.0.clone(), &path).ip_addr(ip);
        if let Some(cookie) = self.session_for(case.principal).await {
            call = call.cookie(&cookie);
        }
        if case.principal == Who::ServiceAccount {
            call = call.bearer(&self.service_token);
        }
        if let Some(body) = case.body {
            call = call.json(body(&ctx));
        }
        let reply = self.app.send(call.build()).await;
        (reply.status, reply.body)
    }
}

/// Run every case and fail with the list of rows whose status differs.
pub async fn authz_cases(world: &World, cases: &[Case]) {
    let mut failures = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let (status, body) = world.send(case, index).await;
        if status != case.expect {
            failures.push(format!("{case:?}: got {status} {body}"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// An id in the token id format that no token has.
pub fn random_token_id() -> String {
    TokenSecret::generate().unwrap().id().to_owned()
}

/// Store an API token of `owner_id` with `scopes`, valid for 90 days, directly in the
/// database; returns its id and text.
pub async fn mint_token(db: &Db, owner_id: &str, scopes: &[&str]) -> (String, String) {
    let secret = TokenSecret::generate().unwrap();
    let at = now();
    let row = ApiTokenRow {
        id: secret.id().to_owned(),
        user_id: owner_id.to_owned(),
        name: "test token".into(),
        token_hash: secret.hash().to_vec(),
        scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
        created_by: None,
        created_at: timestamp(at),
        expires_at: timestamp(at + time::Duration::days(90)),
        last_used_at: None,
        last_used_ip: None,
        revoked_at: None,
    };
    let (repo, insert) = (SqlApiTokenRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &insert).await }))
        .await
        .unwrap();
    (row.id, secret.expose().to_owned())
}

async fn create_service_account(db: &Db, name: &str) -> UserRow {
    let at = timestamp(now());
    let row = UserRow {
        id: random_id(),
        username: name.to_owned(),
        email: None,
        email_verified_at: None,
        display_name: name.to_owned(),
        kind: UserKind::Service,
        disabled: false,
        password_hash: None,
        created_at: at.clone(),
        updated_at: at.clone(),
    };
    let (users, roles, insert) = (
        SqlUserRepo::new(db.clone()),
        SqlRoleRepo::new(db.clone()),
        row.clone(),
    );
    db.tx(move |tx| {
        Box::pin(async move {
            users.create_in(tx, &insert).await?;
            roles.assign_in(tx, &insert.id, VIEWER_ROLE_ID, &at).await?;
            Ok(())
        })
    })
    .await
    .unwrap();
    row
}

/// Insert a grant directly; returns its id.
pub async fn insert_grant(
    db: &Db,
    principal: GrantPrincipal,
    permission: &str,
    scope_type: &str,
    scope_id: &str,
) -> String {
    let row = GrantRow {
        id: random_id(),
        principal,
        permission: permission.to_owned(),
        scope_type: scope_type.to_owned(),
        scope_id: scope_id.to_owned(),
        owner: false,
        created_by: Some("test".into()),
        created_at: timestamp(now()),
    };
    let (repo, insert) = (SqlGrantRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &insert).await }))
        .await
        .unwrap();
    row.id
}

/// Make `user_id` the owner of `scope` directly.
pub async fn set_owner(db: &Db, scope: &Scope, user_id: &str) {
    let (repo, row) = (
        SqlGrantRepo::new(db.clone()),
        owner_row(scope.key(), user_id, "test"),
    );
    db.tx(move |tx| Box::pin(async move { repo.set_owner_in(tx, &row).await }))
        .await
        .unwrap();
}

/// Make the database refuse every change of the owner column of `table`, until
/// [`allow_owner_changes`].
pub async fn refuse_owner_changes(db: &Db, table: &str) {
    match db {
        Db::Sqlite(p) => {
            let sql = format!(
                "CREATE TRIGGER refuse_owner BEFORE UPDATE OF owner_id ON {table} \
                 BEGIN SELECT RAISE(ABORT, 'refused by the test'); END"
            );
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                .execute(&p.writer)
                .await
                .unwrap();
        }
        Db::Postgres(p) => {
            let sql = format!(
                "CREATE FUNCTION refuse_owner() RETURNS trigger LANGUAGE plpgsql AS \
                 $$ BEGIN RAISE EXCEPTION 'refused by the test'; END $$; \
                 CREATE TRIGGER refuse_owner BEFORE UPDATE OF owner_id ON {table} \
                 FOR EACH ROW EXECUTE FUNCTION refuse_owner()"
            );
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                .execute(&p.pool)
                .await
                .unwrap();
        }
    }
}

/// Undo [`refuse_owner_changes`].
pub async fn allow_owner_changes(db: &Db, table: &str) {
    match db {
        Db::Sqlite(p) => {
            sqlx::raw_sql("DROP TRIGGER refuse_owner")
                .execute(&p.writer)
                .await
                .unwrap();
        }
        Db::Postgres(p) => {
            let sql = format!("DROP TRIGGER refuse_owner ON {table}; DROP FUNCTION refuse_owner()");
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                .execute(&p.pool)
                .await
                .unwrap();
        }
    }
}

/// Path patterns the router serves, read from its `Debug` output (axum offers no route
/// listing). Fails when the format changes so the coverage check never passes vacuously.
pub fn router_paths<S>(router: &axum::Router<S>) -> BTreeSet<String> {
    let text = format!("{router:?}");
    // The first `paths: {...}` map is the path router's; the fallback router follows it.
    let start = text
        .find("paths: {")
        .expect("axum Router Debug output lists `paths`; update router_paths for this axum");
    let mut rest = &text[start + "paths: {".len()..];
    let mut paths = BTreeSet::new();
    // Entries look like `RouteId(3): "/api/v1/roles/{id}"`; braces inside the quoted paths
    // are not the end of the map.
    loop {
        rest = rest.trim_start_matches([' ', ',']);
        if rest.starts_with('}') {
            break;
        }
        let open = rest.find(": \"").expect("quoted path in the paths map");
        let after = &rest[open + 3..];
        let close = after.find('"').expect("closing quote of a path");
        paths.insert(after[..close].to_owned());
        rest = &after[close + 1..];
    }
    paths
}

/// Whether a role of these ids holds Admin; convenience for assertions.
pub fn is_admin_role(id: &str) -> bool {
    id == ADMIN_ROLE_ID
}
