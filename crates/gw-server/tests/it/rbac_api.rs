//! Roles, role assignments, grants and the catalog: allow, deny and not-found rows, the
//! grant ceiling, last-admin protection, and changes applying live to existing sessions.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness};

use auth_support::{Call, Reply, all_sessions};
use authz::{Case, Ctx, Relation, Who, World, authz_cases, case, insert_grant};
use axum::http::{Method, StatusCode};
use gw_db::repo::grants::{GLOBAL_SCOPE, GrantPrincipal, GrantRepo, SqlGrantRepo};
use gw_db::repo::roles::{ADMIN_ROLE_ID, USER_ROLE_ID, VIEWER_ROLE_ID};
use gw_server::audit::AuditOutcome;
use gw_server::auth::AuthError;
use gw_server::auth::accounts::Accounts;
use gw_server::rbac::catalog::{Level, Verb};
use gw_server::rbac::manage::{OwnerTransfer, Rbac, transfer_error};
use gw_server::rbac::scope::Scope;
use gw_server::rbac::{Authz, EffectiveGrants};
use harness::with_each_backend;
use serde_json::{Value, json};
use std::sync::Arc;

const ROLES: &str = "/api/v1/roles";
const ROLE: &str = "/api/v1/roles/{role}";
const USER_ROLES: &str = "/api/v1/users/{user}/roles";
const USER_ROLE: &str = "/api/v1/users/{user}/roles/{role}";
const GRANTS_ON_SERVER: &str = "/api/v1/grants?scope_type=server&scope_id={server}";
const GRANTS: &str = "/api/v1/grants";
const GRANT: &str = "/api/v1/grants/{grant}";

fn new_role(ctx: &Ctx) -> Value {
    json!({ "name": format!("role-{}", ctx.unique), "verbs": ["server.view"] })
}

fn describe(_: &Ctx) -> Value {
    json!({ "description": "changed" })
}

fn share_view(ctx: &Ctx) -> Value {
    json!({
        "principal_type": "user",
        "principal_id": ctx.member,
        "permission": "level:view",
        "scope_type": "server",
        "scope_id": ctx.server,
    })
}

fn route_cases() -> Vec<Case> {
    use Relation::{Other, Own, Unknown};
    use Who::{Admin, Anonymous, Granted, Named, Operator, Owner, Unrelated};
    let (ok, created, gone) = (StatusCode::OK, StatusCode::CREATED, StatusCode::NO_CONTENT);
    let (unauth, forbidden, hidden, conflict) = (
        StatusCode::UNAUTHORIZED,
        StatusCode::FORBIDDEN,
        StatusCode::NOT_FOUND,
        StatusCode::CONFLICT,
    );
    vec![
        // Catalog: any signed-in principal.
        case(
            Method::GET,
            "/api/v1/permissions/catalog",
            Anonymous,
            Own,
            unauth,
        ),
        case(
            Method::GET,
            "/api/v1/permissions/catalog",
            Unrelated,
            Own,
            ok,
        ),
        // Roles.
        case(Method::GET, ROLES, Anonymous, Own, unauth),
        case(Method::GET, ROLES, Unrelated, Own, forbidden),
        case(Method::GET, ROLES, Operator, Own, forbidden),
        case(Method::GET, ROLES, Named("usermgr"), Own, ok),
        case(Method::GET, ROLES, Admin, Own, ok),
        case(Method::POST, ROLES, Anonymous, Own, unauth).with_body(new_role),
        case(Method::POST, ROLES, Unrelated, Own, forbidden).with_body(new_role),
        case(Method::POST, ROLES, Admin, Own, created).with_body(new_role),
        case(Method::GET, ROLE, Unrelated, Own, forbidden),
        case(Method::GET, ROLE, Admin, Own, ok),
        case(Method::GET, ROLE, Admin, Other, ok),
        case(Method::GET, ROLE, Admin, Unknown, hidden),
        case(Method::PATCH, ROLE, Anonymous, Own, unauth).with_body(describe),
        case(Method::PATCH, ROLE, Unrelated, Own, forbidden).with_body(describe),
        case(Method::PATCH, ROLE, Admin, Own, ok).with_body(describe),
        case(Method::PATCH, ROLE, Admin, Other, ok).with_body(describe),
        case(Method::PATCH, ROLE, Admin, Unknown, hidden).with_body(describe),
        case(Method::DELETE, ROLE, Anonymous, Own, unauth),
        case(Method::DELETE, ROLE, Unrelated, Own, forbidden),
        case(Method::DELETE, ROLE, Admin, Own, gone),
        case(Method::DELETE, ROLE, Admin, Other, conflict),
        case(Method::DELETE, ROLE, Admin, Unknown, hidden),
        // Role assignments.
        case(Method::GET, USER_ROLES, Anonymous, Other, unauth),
        case(Method::GET, USER_ROLES, Unrelated, Own, forbidden),
        case(Method::GET, USER_ROLES, Unrelated, Other, forbidden),
        case(Method::GET, USER_ROLES, Admin, Other, ok),
        case(Method::GET, USER_ROLES, Admin, Unknown, hidden),
        case(Method::PUT, USER_ROLE, Anonymous, Other, unauth),
        case(Method::PUT, USER_ROLE, Unrelated, Other, forbidden),
        case(Method::PUT, USER_ROLE, Named("usermgr"), Own, gone),
        case(Method::PUT, USER_ROLE, Named("usermgr"), Other, forbidden),
        case(Method::PUT, USER_ROLE, Admin, Other, gone),
        case(Method::PUT, USER_ROLE, Admin, Unknown, hidden),
        case(Method::DELETE, USER_ROLE, Anonymous, Other, unauth),
        case(Method::DELETE, USER_ROLE, Unrelated, Other, forbidden),
        case(Method::DELETE, USER_ROLE, Admin, Other, gone),
        case(Method::DELETE, USER_ROLE, Admin, Unknown, hidden),
        // Grants on an entity: the Permission level, the owner or an Admin; others see 404.
        case(Method::GET, GRANTS_ON_SERVER, Anonymous, Own, unauth),
        case(Method::GET, GRANTS_ON_SERVER, Owner, Own, ok),
        case(
            Method::GET,
            GRANTS_ON_SERVER,
            Granted(Level::Permission),
            Own,
            ok,
        ),
        case(
            Method::GET,
            GRANTS_ON_SERVER,
            Granted(Level::View),
            Own,
            forbidden,
        ),
        case(Method::GET, GRANTS_ON_SERVER, Unrelated, Own, hidden),
        case(Method::GET, GRANTS_ON_SERVER, Owner, Other, hidden),
        case(Method::GET, GRANTS_ON_SERVER, Admin, Other, ok),
        case(Method::GET, GRANTS_ON_SERVER, Admin, Unknown, hidden),
        case(Method::POST, GRANTS, Anonymous, Own, unauth).with_body(share_view),
        case(Method::POST, GRANTS, Owner, Own, created).with_body(share_view),
        case(
            Method::POST,
            GRANTS,
            Granted(Level::Permission),
            Own,
            created,
        )
        .with_body(share_view),
        case(Method::POST, GRANTS, Granted(Level::Edit), Own, forbidden).with_body(share_view),
        case(Method::POST, GRANTS, Unrelated, Own, hidden).with_body(share_view),
        case(Method::POST, GRANTS, Owner, Other, hidden).with_body(share_view),
        case(Method::POST, GRANTS, Admin, Other, created).with_body(share_view),
        case(Method::POST, GRANTS, Admin, Unknown, hidden).with_body(share_view),
        case(Method::DELETE, GRANT, Anonymous, Own, unauth),
        case(Method::DELETE, GRANT, Owner, Own, gone),
        case(Method::DELETE, GRANT, Granted(Level::Permission), Own, gone),
        case(Method::DELETE, GRANT, Granted(Level::View), Own, forbidden),
        case(Method::DELETE, GRANT, Unrelated, Own, hidden),
        case(Method::DELETE, GRANT, Owner, Other, hidden),
        case(Method::DELETE, GRANT, Admin, Other, gone),
        case(Method::DELETE, GRANT, Admin, Unknown, hidden),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn rbac_routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let mut world = World::new(db).await;
        // A delegated user manager: can read roles and assign roles within its own verbs.
        world
            .add_user(
                "usermgr",
                &[USER_ROLE_ID],
                &[Verb::UserManage, Verb::RoleManage, Verb::ServerView],
            )
            .await;
        authz_cases(&world, &route_cases()).await;
    })
    .await;
}

/// Send a request as `who` and return the status and the body.
async fn call(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut call = Call::new(method, path).ip(77);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

fn exceeds(reply: &(StatusCode, Value)) -> bool {
    reply.0 == StatusCode::FORBIDDEN && reply.1["code"] == "grant_exceeds_actor"
}

#[tokio::test(flavor = "multi_thread")]
async fn delegated_managers_cannot_escalate() {
    with_each_backend(|db, _| async move {
        let mut world = World::new(db).await;
        let delegate = Who::Named("delegate");
        world
            .add_user(
                "delegate",
                &[USER_ROLE_ID],
                &[Verb::UserManage, Verb::RoleManage, Verb::ServerView],
            )
            .await;
        let member = world.fresh_member().await;
        let admin_id = world.admin.0.id.clone();

        // Cannot assign the Admin role.
        let reply = call(
            &world,
            delegate,
            Method::PUT,
            &format!("/api/v1/users/{member}/roles/{ADMIN_ROLE_ID}"),
            None,
        )
        .await;
        assert!(exceeds(&reply), "{reply:?}");
        // Cannot reset an Admin's password.
        let reply = call(
            &world,
            delegate,
            Method::POST,
            &format!("/api/v1/users/{admin_id}/password-reset"),
            None,
        )
        .await;
        assert!(exceeds(&reply), "{reply:?}");
        // Cannot reset an Admin's second factor: the shared target check refuses it.
        let authz = authz_for(&world, &world.named["delegate"].0).await;
        let refused = Rbac::new(&world.app.state)
            .unwrap()
            .target_account(&authz, &admin_id, "user.mfa_reset", None)
            .await
            .unwrap_err();
        assert_eq!(refused.code(), "grant_exceeds_actor");
        // Cannot create or extend a role with a verb it lacks.
        let reply = call(
            &world,
            delegate,
            Method::POST,
            "/api/v1/roles",
            Some(json!({ "name": "sneaky", "verbs": ["audit.read"] })),
        )
        .await;
        assert!(exceeds(&reply), "{reply:?}");
        let role = world.fresh_role().await;
        let reply = call(
            &world,
            delegate,
            Method::PATCH,
            &format!("/api/v1/roles/{role}"),
            Some(json!({ "verbs": ["server.view", "system.update"] })),
        )
        .await;
        assert!(exceeds(&reply), "{reply:?}");
        // Within its own verbs it can.
        let reply = call(
            &world,
            delegate,
            Method::PUT,
            &format!("/api/v1/users/{member}/roles/{role}"),
            None,
        )
        .await;
        assert_eq!(reply.0, StatusCode::NO_CONTENT, "{reply:?}");
        // Cannot turn on require_mfa; only an Admin can, and that is audited.
        let reply = call(
            &world,
            delegate,
            Method::PATCH,
            &format!("/api/v1/roles/{role}"),
            Some(json!({ "require_mfa": true })),
        )
        .await;
        assert_eq!(reply.0, StatusCode::FORBIDDEN, "{reply:?}");
        let reply = call(
            &world,
            Who::Admin,
            Method::PATCH,
            &format!("/api/v1/roles/{role}"),
            Some(json!({ "require_mfa": true })),
        )
        .await;
        assert_eq!(reply.0, StatusCode::OK, "{reply:?}");
        assert_eq!(reply.1["require_mfa"], true);
        let events = world.app.audit.events();
        assert!(
            events
                .iter()
                .any(|e| e.action == "role.require_mfa" && e.outcome == AuditOutcome::Success)
        );
        assert!(
            events
                .iter()
                .any(|e| e.action == "role.assign" && e.outcome == AuditOutcome::Denied)
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn permission_level_holders_share_up_to_their_level() {
    with_each_backend(|db, _| async move {
        let world = World::new(db).await;
        let holder = Who::Granted(Level::Permission);
        let server = world.entities.server_own.clone();
        let member = world.fresh_member().await;
        let share = |permission: &str| {
            json!({
                "principal_type": "user",
                "principal_id": member,
                "permission": permission,
                "scope_type": "server",
                "scope_id": server,
            })
        };
        for (permission, allowed) in [
            ("level:admin", false),
            ("level:edit", false),
            ("level:start", false),
            ("server.start", false),
            ("level:view", true),
            ("level:permission", true),
        ] {
            let reply = call(
                &world,
                holder,
                Method::POST,
                "/api/v1/grants",
                Some(share(permission)),
            )
            .await;
            if allowed {
                assert_eq!(reply.0, StatusCode::CREATED, "{permission}: {reply:?}");
            } else {
                assert!(exceeds(&reply), "{permission}: {reply:?}");
            }
        }
        // Holding the Admin level without owning does not let a holder grant it either.
        let reply = call(
            &world,
            Who::Granted(Level::Admin),
            Method::POST,
            "/api/v1/grants",
            Some(share("level:admin")),
        )
        .await;
        assert!(exceeds(&reply), "{reply:?}");
        // The owner can, and the owner row itself cannot be deleted.
        let reply = call(
            &world,
            Who::Owner,
            Method::POST,
            "/api/v1/grants",
            Some(share("level:admin")),
        )
        .await;
        assert_eq!(reply.0, StatusCode::CREATED, "{reply:?}");
        let created_name = reply.1["principal_name"].as_str().unwrap().to_owned();
        assert!(
            !created_name.is_empty() && created_name != member,
            "{reply:?}"
        );
        let grants = call(
            &world,
            Who::Owner,
            Method::GET,
            &format!("/api/v1/grants?scope_type=server&scope_id={server}"),
            None,
        )
        .await;
        for row in grants.1.as_array().unwrap() {
            if row["principal_id"] == member.as_str() {
                assert_eq!(row["principal_name"], created_name.as_str(), "{row}");
            }
        }
        let owner_grant = grants
            .1
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["owner"] == true)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let reply = call(
            &world,
            Who::Owner,
            Method::DELETE,
            &format!("/api/v1/grants/{owner_grant}"),
            None,
        )
        .await;
        assert_eq!(reply.0, StatusCode::CONFLICT, "{reply:?}");
    })
    .await;
}

async fn authz_for(world: &World, user: &gw_db::repo::users::UserRow) -> Authz {
    let grants = EffectiveGrants::load(world.db(), &user.id).await.unwrap();
    Authz::for_user(user, Arc::new(grants))
}

#[tokio::test(flavor = "multi_thread")]
async fn impersonation_needs_a_superset_or_admin() {
    with_each_backend(|db, _| async move {
        let mut world = World::new(db).await;
        let base = [Verb::UserManage, Verb::ServerView];
        world.add_user("weaker", &[], &base).await;
        world
            .add_user(
                "equal",
                &[],
                &[Verb::UserManage, Verb::ServerView, Verb::AuditRead],
            )
            .await;
        let target = world
            .add_user("target", &[], &[Verb::UserManage, Verb::AuditRead])
            .await
            .0;
        let rbac = Rbac::new(&world.app.state).unwrap();
        let actions = [
            "user.password_reset_issued",
            "user.mfa_reset",
            "user.sessions_reset",
            "user.disable",
            "user.email_change",
        ];
        let weaker = authz_for(&world, &world.named["weaker"].0).await;
        let equal = authz_for(&world, &world.named["equal"].0).await;
        let admin = authz_for(&world, &world.admin.0).await;
        for action in actions {
            let refused = rbac
                .target_account(&weaker, &target.id, action, None)
                .await
                .unwrap_err();
            assert_eq!(refused.code(), "grant_exceeds_actor", "{action}");
            assert!(
                rbac.target_account(&equal, &target.id, action, None)
                    .await
                    .is_ok(),
                "{action}"
            );
            assert!(
                rbac.target_account(&admin, &target.id, action, None)
                    .await
                    .is_ok(),
                "{action}"
            );
        }

        // Through the routes: password reset, role edits and global grant edits.
        let role = world.fresh_role().await;
        let routes = |id: &str| {
            vec![
                (
                    Method::POST,
                    format!("/api/v1/users/{id}/password-reset"),
                    None,
                ),
                (
                    Method::PUT,
                    format!("/api/v1/users/{id}/roles/{role}"),
                    None,
                ),
                (
                    Method::POST,
                    "/api/v1/grants".to_owned(),
                    Some(json!({
                        "principal_type": "user",
                        "principal_id": id,
                        "permission": "server.view",
                        "scope_type": "global",
                    })),
                ),
            ]
        };
        for (method, path, body) in routes(&target.id) {
            let reply = call(
                &world,
                Who::Named("weaker"),
                method.clone(),
                &path,
                body.clone(),
            )
            .await;
            assert!(exceeds(&reply), "{method} {path}: {reply:?}");
            let reply = call(
                &world,
                Who::Named("equal"),
                method.clone(),
                &path,
                body.clone(),
            )
            .await;
            assert!(reply.0.is_success(), "{method} {path}: {reply:?}");
        }
        // Entity grants count too: a target with Edit on a server the actor cannot edit.
        let scoped = world.fresh_member().await;
        insert_grant(
            world.db(),
            GrantPrincipal::User(scoped.clone()),
            &Level::Edit.stored(),
            "server",
            &world.entities.server_own,
        )
        .await;
        let refused = rbac
            .target_account(&equal, &scoped, "user.disable", None)
            .await
            .unwrap_err();
        assert_eq!(refused.code(), "grant_exceeds_actor");
        assert!(
            rbac.target_account(&admin, &scoped, "user.disable", None)
                .await
                .is_ok()
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_last_enabled_admin_cannot_be_removed() {
    with_each_backend(|db, _| async move {
        let world = World::new(db).await;
        let admin = world.admin.0.id.clone();
        let path = format!("/api/v1/users/{admin}/roles/{ADMIN_ROLE_ID}");
        let reply = call(&world, Who::Admin, Method::DELETE, &path, None).await;
        assert_eq!(reply.0, StatusCode::CONFLICT, "{reply:?}");
        assert_eq!(reply.1["code"], "last_admin");
        let disabled = Accounts::new(world.db(), &world.app.state.auth)
            .set_disabled(&admin, true, gw_server::audit::AuditActor::LocalCli)
            .await;
        assert!(
            matches!(disabled, Err(AuthError::LastAdmin)),
            "{disabled:?}"
        );

        // With a second enabled Admin, the first can step down and stays signed in.
        let second = world.app.user("second-admin", true).await.0;
        let cookie = world.session_for(Who::Admin).await.unwrap();
        let reply = world
            .app
            .send(Call::delete(&path).cookie(&cookie).build())
            .await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{:?}", reply.body);
        assert_eq!(reply.session_cookie(), None);
        let session = world
            .app
            .send(Call::get("/api/v1/session").cookie(&cookie).build())
            .await;
        assert_eq!(session.status, StatusCode::OK);
        assert_eq!(session.body["permissions"]["admin"], false);
        // Now the second Admin is the last one.
        let refused = Accounts::new(world.db(), &world.app.state.auth)
            .set_disabled(&second.id, true, gw_server::audit::AuditActor::LocalCli)
            .await;
        assert!(matches!(refused, Err(AuthError::LastAdmin)), "{refused:?}");
    })
    .await;
}

/// Send a request carrying the session `cookie`.
async fn send_as(
    world: &World,
    cookie: &str,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Reply {
    let mut call = Call::new(method, path).ip(78).cookie(cookie);
    if let Some(body) = body {
        call = call.json(body);
    }
    world.app.send(call.build()).await
}

/// `GET /api/v1/session` with `cookie`, which must still be signed in.
async fn signed_in(world: &World, cookie: &str) -> Value {
    let reply = send_as(world, cookie, Method::GET, "/api/v1/session", None).await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    assert_eq!(reply.session_cookie(), None, "the session id is unchanged");
    reply.body
}

/// Stored session id hashes of `user_id`, sorted.
async fn sessions_of(world: &World, user_id: &str) -> Vec<Vec<u8>> {
    let mut hashes: Vec<_> = all_sessions(world.db())
        .await
        .into_iter()
        .filter(|(_, user, _, _)| user == user_id)
        .map(|(hash, _, _, _)| hash)
        .collect();
    hashes.sort();
    hashes
}

/// Create a custom role holding `verbs` with the Admin session `admin`; returns its id.
async fn custom_role(world: &World, admin: &str, name: &str, verbs: &[&str]) -> String {
    let body = Some(json!({ "name": name, "verbs": verbs }));
    let role = change(world, admin, Method::POST, ROLES, body).await;
    role["id"].as_str().unwrap().to_owned()
}

/// Send a change as `actor` and check it succeeded without touching the actor's cookie.
async fn change(
    world: &World,
    actor: &str,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Value {
    let reply = send_as(world, actor, method.clone(), path, body).await;
    assert!(
        reply.status.is_success(),
        "{method} {path}: {} {:?}",
        reply.status,
        reply.body
    );
    assert_eq!(reply.session_cookie(), None, "{method} {path} set a cookie");
    reply.body
}

fn global_grant(user_id: &str, verb: &str) -> Value {
    json!({
        "principal_type": "user",
        "principal_id": user_id,
        "permission": verb,
        "scope_type": GLOBAL_SCOPE,
    })
}

fn server_grant(user_id: &str, server: &str) -> Value {
    json!({
        "principal_type": "user",
        "principal_id": user_id,
        "permission": "level:permission",
        "scope_type": "server",
        "scope_id": server,
    })
}

fn has_verb(session: &Value, verb: &str) -> bool {
    session["permissions"]["verbs"]
        .as_array()
        .is_some_and(|verbs| verbs.iter().any(|v| v == verb))
}

#[tokio::test(flavor = "multi_thread")]
async fn granted_access_applies_to_the_existing_session() {
    with_each_backend(|db, _| async move {
        let mut world = World::new(db).await;
        let target_id = world.add_user("target", &[USER_ROLE_ID], &[]).await.0.id;
        let cookie = world.session_for(Who::Named("target")).await.unwrap();
        let admin = world.session_for(Who::Admin).await.unwrap();
        let sessions = sessions_of(&world, &target_id).await;
        let own_roles = format!("/api/v1/users/{target_id}/roles");
        let server = world.entities.server_own.clone();
        let server_grants = format!("/api/v1/grants?scope_type=server&scope_id={server}");
        let new_role = |name: &str| Some(json!({ "name": name }));

        // Each request is denied first, which also caches the target's grants.
        let reply = send_as(&world, &cookie, Method::GET, &own_roles, None).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{:?}", reply.body);
        let reply = send_as(&world, &cookie, Method::POST, ROLES, new_role("a")).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{:?}", reply.body);
        let reply = send_as(&world, &cookie, Method::GET, &server_grants, None).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{:?}", reply.body);

        // A role assignment applies on the next request of the same session.
        let role = custom_role(&world, &admin, "managers", &["user.manage"]).await;
        let path = format!("/api/v1/users/{target_id}/roles/{role}");
        change(&world, &admin, Method::PUT, &path, None).await;
        let reply = send_as(&world, &cookie, Method::GET, &own_roles, None).await;
        assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);

        // So does a global grant.
        let grant = global_grant(&target_id, "role.manage");
        change(&world, &admin, Method::POST, GRANTS, Some(grant)).await;
        let reply = send_as(&world, &cookie, Method::POST, ROLES, new_role("b")).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{:?}", reply.body);

        // And an entity grant.
        let grant = server_grant(&target_id, &server);
        change(&world, &admin, Method::POST, GRANTS, Some(grant)).await;
        let reply = send_as(&world, &cookie, Method::GET, &server_grants, None).await;
        assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);

        let session = signed_in(&world, &cookie).await;
        assert!(has_verb(&session, "user.manage"), "{session}");
        assert!(has_verb(&session, "role.manage"), "{session}");
        assert_eq!(sessions_of(&world, &target_id).await, sessions);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn revoked_access_applies_to_the_existing_session_without_signing_out() {
    with_each_backend(|db, _| async move {
        let mut world = World::new(db).await;
        let admin = world.session_for(Who::Admin).await.unwrap();
        let managers = custom_role(&world, &admin, "managers", &["user.manage"]).await;
        let target_id = world
            .add_user("target", &[USER_ROLE_ID, managers.as_str()], &[])
            .await
            .0
            .id;
        let cookie = world.session_for(Who::Named("target")).await.unwrap();
        let sessions = sessions_of(&world, &target_id).await;
        let own_roles = format!("/api/v1/users/{target_id}/roles");
        let server = world.entities.server_own.clone();
        let server_grants = format!("/api/v1/grants?scope_type=server&scope_id={server}");
        let new_role = |name: &str| Some(json!({ "name": name }));
        let global = change(
            &world,
            &admin,
            Method::POST,
            GRANTS,
            Some(global_grant(&target_id, "role.manage")),
        )
        .await;
        let entity = change(
            &world,
            &admin,
            Method::POST,
            GRANTS,
            Some(server_grant(&target_id, &server)),
        )
        .await;

        // Allowed first, which also caches the target's grants.
        let reply = send_as(&world, &cookie, Method::GET, &own_roles, None).await;
        assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
        let reply = send_as(&world, &cookie, Method::POST, ROLES, new_role("a")).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{:?}", reply.body);
        let reply = send_as(&world, &cookie, Method::GET, &server_grants, None).await;
        assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);

        // Removing the role denies its verbs on the next request; the session stays.
        let path = format!("/api/v1/users/{target_id}/roles/{managers}");
        change(&world, &admin, Method::DELETE, &path, None).await;
        let reply = send_as(&world, &cookie, Method::GET, &own_roles, None).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{:?}", reply.body);
        assert!(!has_verb(&signed_in(&world, &cookie).await, "user.manage"));

        // Deleting a role the account holds does the same.
        let doomed = custom_role(&world, &admin, "doomed", &["user.manage"]).await;
        let path = format!("/api/v1/users/{target_id}/roles/{doomed}");
        change(&world, &admin, Method::PUT, &path, None).await;
        let reply = send_as(&world, &cookie, Method::GET, &own_roles, None).await;
        assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
        let path = format!("/api/v1/roles/{doomed}");
        change(&world, &admin, Method::DELETE, &path, None).await;
        let reply = send_as(&world, &cookie, Method::GET, &own_roles, None).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{:?}", reply.body);
        signed_in(&world, &cookie).await;

        // Removing a global grant.
        let path = format!("/api/v1/grants/{}", global["id"].as_str().unwrap());
        change(&world, &admin, Method::DELETE, &path, None).await;
        let reply = send_as(&world, &cookie, Method::POST, ROLES, new_role("b")).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{:?}", reply.body);
        assert!(!has_verb(&signed_in(&world, &cookie).await, "role.manage"));

        // Removing an entity grant hides the entity again.
        let path = format!("/api/v1/grants/{}", entity["id"].as_str().unwrap());
        change(&world, &admin, Method::DELETE, &path, None).await;
        let reply = send_as(&world, &cookie, Method::GET, &server_grants, None).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{:?}", reply.body);

        signed_in(&world, &cookie).await;
        assert_eq!(sessions_of(&world, &target_id).await, sessions);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn changing_own_access_keeps_the_session_id() {
    with_each_backend(|db, _| async move {
        let world = World::new(db).await;
        let admin_id = world.admin.0.id.clone();
        let cookie = world.session_for(Who::Admin).await.unwrap();
        let sessions = sessions_of(&world, &admin_id).await;

        let viewer = format!("/api/v1/users/{admin_id}/roles/{VIEWER_ROLE_ID}");
        change(&world, &cookie, Method::PUT, &viewer, None).await;
        change(&world, &cookie, Method::DELETE, &viewer, None).await;

        let grant = global_grant(&admin_id, "audit.read");
        let grant = change(&world, &cookie, Method::POST, GRANTS, Some(grant)).await;
        let path = format!("/api/v1/grants/{}", grant["id"].as_str().unwrap());
        change(&world, &cookie, Method::DELETE, &path, None).await;

        let role = custom_role(&world, &cookie, "mine", &["server.view"]).await;
        let path = format!("/api/v1/users/{admin_id}/roles/{role}");
        change(&world, &cookie, Method::PUT, &path, None).await;
        change(
            &world,
            &cookie,
            Method::DELETE,
            &format!("/api/v1/roles/{role}"),
            None,
        )
        .await;

        assert_eq!(
            signed_in(&world, &cookie).await["permissions"]["admin"],
            true
        );
        assert_eq!(sessions_of(&world, &admin_id).await, sessions);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn built_in_roles_are_protected_and_require_no_mfa() {
    with_each_backend(|db, _| async move {
        let world = World::new(db).await;
        let (status, roles) = call(&world, Who::Admin, Method::GET, "/api/v1/roles", None).await;
        assert_eq!(status, StatusCode::OK);
        let roles = roles.as_array().unwrap();
        let builtin: Vec<_> = roles.iter().filter(|r| r["builtin"] == true).collect();
        assert_eq!(builtin.len(), 4);
        for role in &builtin {
            assert_eq!(role["require_mfa"], false, "{role}");
        }
        let admin = roles.iter().find(|r| r["id"] == ADMIN_ROLE_ID).unwrap();
        assert_eq!(admin["verbs"].as_array().unwrap().len(), Verb::ALL.len());
        let path = format!("/api/v1/roles/{ADMIN_ROLE_ID}");
        let reply = call(
            &world,
            Who::Admin,
            Method::PATCH,
            &path,
            Some(json!({ "verbs": [] })),
        )
        .await;
        assert_eq!(reply.0, StatusCode::CONFLICT, "{reply:?}");
        let reply = call(
            &world,
            Who::Admin,
            Method::PATCH,
            &path,
            Some(json!({ "name": "Root" })),
        )
        .await;
        assert_eq!(reply.0, StatusCode::CONFLICT, "{reply:?}");
        let reply = call(&world, Who::Admin, Method::DELETE, &path, None).await;
        assert_eq!(reply.0, StatusCode::CONFLICT, "{reply:?}");
        // Other built-ins keep their names but their verbs can change.
        let viewer = format!("/api/v1/roles/{VIEWER_ROLE_ID}");
        let reply = call(
            &world,
            Who::Admin,
            Method::PATCH,
            &viewer,
            Some(json!({ "verbs": ["server.view"], "expected_version": 1 })),
        )
        .await;
        assert_eq!(reply.0, StatusCode::OK, "{reply:?}");
        assert_eq!(reply.1["verbs"], json!(["server.view"]));
        let stale = call(
            &world,
            Who::Admin,
            Method::PATCH,
            &viewer,
            Some(json!({ "description": "x", "expected_version": 1 })),
        )
        .await;
        assert_eq!(stale.0, StatusCode::PRECONDITION_FAILED, "{stale:?}");
        let reply = call(
            &world,
            Who::Admin,
            Method::POST,
            "/api/v1/roles",
            Some(json!({ "name": "x", "verbs": ["no.such"] })),
        )
        .await;
        assert_eq!(reply.0, StatusCode::BAD_REQUEST, "{reply:?}");
    })
    .await;
}

async fn apply(world: &World, transfer: &OwnerTransfer) -> Result<bool, gw_db::DbError> {
    let transfer = transfer.clone();
    world
        .db()
        .tx(move |tx| Box::pin(async move { transfer.apply_in(tx).await }))
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn ownership_transfers_only_through_owner_or_admin() {
    with_each_backend(|db, _| async move {
        let world = World::new(db).await;
        let rbac = Rbac::new(&world.app.state).unwrap();
        let ip = "192.0.2.9".parse().unwrap();
        let scope = Scope::server(world.entities.server_own.clone())
            .on_host(world.entities.host_own.clone());
        let member = world.fresh_member().await;
        let holder = authz_for(&world, &world.levels[&Level::Permission].0).await;
        let refused = rbac
            .check_transfer(&holder, &scope, &member, ip)
            .await
            .unwrap_err();
        assert_eq!(refused.code(), "grant_exceeds_actor");
        let stranger = authz_for(&world, &world.unrelated.0).await;
        let hidden = rbac
            .check_transfer(&stranger, &scope, &member, ip)
            .await
            .unwrap_err();
        assert_eq!(hidden.code(), "not_found");
        let owner = authz_for(&world, &world.owner.0).await;
        let transfer = rbac
            .check_transfer(&owner, &scope, &member, ip)
            .await
            .unwrap();
        assert!(apply(&world, &transfer).await.unwrap());
        rbac.owner_transferred(&owner, &transfer, ip);
        let new_owner = EffectiveGrants::load(world.db(), &member).await.unwrap();
        assert!(new_owner.owns(scope.key()));
        assert!(new_owner.has(Verb::ServerDelete, Some(&scope)));
        let old_owner = EffectiveGrants::load(world.db(), &world.owner.0.id)
            .await
            .unwrap();
        assert!(!old_owner.owns(scope.key()));
        // Only the server's own grants moved; owning the host still covers servers on it.
        let bare = Scope::server(world.entities.server_own.clone());
        assert!(!old_owner.has(Verb::ServerView, Some(&bare)));
        assert!(old_owner.has(Verb::ServerView, Some(&scope)));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_is_refused_when_the_owner_changed_since_its_check() {
    with_each_backend(|db, _| async move {
        let world = World::new(db).await;
        let rbac = Rbac::new(&world.app.state).unwrap();
        let grants = SqlGrantRepo::new(world.db().clone());
        let ip = "192.0.2.9".parse().unwrap();
        let server = world.entities.server_own.clone();
        let scope = Scope::server(server.clone());
        let (first, second) = (world.fresh_member().await, world.fresh_member().await);
        let admin = authz_for(&world, &world.admin.0).await;
        let owner = authz_for(&world, &world.owner.0).await;

        // Naming the current owner keeps even the grant row.
        let before = grants.for_scope("server", &server).await.unwrap();
        let same = rbac
            .check_transfer(&admin, &scope, &world.owner.0.id, ip)
            .await
            .unwrap();
        assert!(!apply(&world, &same).await.unwrap());
        assert_eq!(grants.for_scope("server", &server).await.unwrap(), before);

        let to_first = rbac
            .check_transfer(&admin, &scope, &first, ip)
            .await
            .unwrap();
        let to_second = rbac
            .check_transfer(&owner, &scope, &second, ip)
            .await
            .unwrap();
        assert!(apply(&world, &to_first).await.unwrap());
        let late = transfer_error(apply(&world, &to_second).await.unwrap_err());
        assert_eq!(late.code(), "conflict");
        assert_eq!(
            grants.owner_of("server", &server).await.unwrap(),
            Some(first.clone())
        );
        let loser = EffectiveGrants::load(world.db(), &second).await.unwrap();
        assert!(!loser.owns(scope.key()));

        // Grants cached before the change still name the previous owner.
        let stale = rbac
            .check_transfer(&owner, &scope, &second, ip)
            .await
            .unwrap_err();
        assert_eq!(stale.code(), "conflict");
    })
    .await;
}
