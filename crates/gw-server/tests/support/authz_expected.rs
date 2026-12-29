//! The authorization matrix's expectations: one row per route with the access it is meant to
//! need, written down independently of the code's own policy table.
//!
//! The matrix test fails when this list and the router disagree about the routes or the policy
//! of a route, so adding or changing a route means adding or changing its row here.
//!
//! How to read a row: [`Need`] names who may reach the handler; the matrix derives what each
//! principal must get from it (see `authz_matrix.rs`).
#![allow(dead_code, unreachable_pub)]

use axum::http::Method;

/// What a route needs from its caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// Anyone, with or without an account.
    Public,
    /// Anyone while a setting is on; otherwise a session or token with a verb, so anonymous
    /// callers are refused here.
    PublicBySetting,
    /// Any signed-in account, acting on its own data.
    Session,
    /// Like [`Need::Session`], and the route names a resource of the caller: another
    /// account's resource is refused.
    Mine,
    /// One of the verbs, held globally.
    Global(&'static [&'static str]),
    /// One of the verbs on the entity the route names, or globally. Without an entity in the
    /// path the handler filters or checks the entity named in the request.
    Scoped(&'static [&'static str]),
}

/// A route and what it needs.
#[derive(Debug, Clone)]
pub struct Row {
    /// HTTP method.
    pub method: Method,
    /// Path pattern as the router matches it.
    pub path: &'static str,
    /// What the caller needs.
    pub need: Need,
}

const fn route(method: Method, path: &'static str, need: Need) -> Row {
    Row { method, path, need }
}

impl Need {
    /// The policy text the route table prints for this need, for comparison with the router.
    pub fn policy_text(self) -> String {
        match self {
            Self::Public | Self::PublicBySetting => "public".into(),
            Self::Session | Self::Mine => "authenticated".into(),
            Self::Global(verbs) => format!("global {}", verbs.join("|")),
            Self::Scoped(verbs) => format!("scoped {}", verbs.join("|")),
        }
    }
}

/// Every route of the server API.
pub static EXPECTED: &[Row] = &[
    route(Method::GET, "/healthz", Need::Public),
    route(Method::GET, "/readyz", Need::Public),
    route(Method::GET, "/api/v1/setup", Need::Public),
    route(Method::POST, "/api/v1/setup", Need::Public),
    route(Method::POST, "/api/v1/auth/login", Need::Public),
    route(Method::POST, "/api/v1/auth/logout", Need::Public),
    route(Method::POST, "/api/v1/auth/reset", Need::Public),
    route(Method::GET, "/api/v1/session", Need::Session),
    route(Method::DELETE, "/api/v1/sessions", Need::Session),
    route(Method::POST, "/api/v1/me/password", Need::Session),
    route(
        Method::POST,
        "/api/v1/users/{id}/password-reset",
        Need::Global(&["user.manage"]),
    ),
    route(Method::GET, "/api/v1/me/mfa", Need::Session),
    route(Method::POST, "/api/v1/me/mfa/totp/begin", Need::Session),
    route(Method::POST, "/api/v1/me/mfa/totp/confirm", Need::Session),
    route(Method::POST, "/api/v1/me/mfa/disable", Need::Session),
    route(Method::POST, "/api/v1/me/mfa/recovery-codes", Need::Session),
    route(Method::POST, "/api/v1/auth/mfa", Need::Session),
    route(
        Method::DELETE,
        "/api/v1/users/{id}/mfa",
        Need::Global(&["user.manage"]),
    ),
    route(Method::GET, "/api/v1/permissions/catalog", Need::Session),
    route(
        Method::GET,
        "/api/v1/roles",
        Need::Global(&["role.manage", "user.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/roles",
        Need::Global(&["role.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/roles/{id}",
        Need::Global(&["role.manage", "user.manage"]),
    ),
    route(
        Method::PATCH,
        "/api/v1/roles/{id}",
        Need::Global(&["role.manage"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/roles/{id}",
        Need::Global(&["role.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/users/{id}/roles",
        Need::Global(&["user.manage"]),
    ),
    route(
        Method::PUT,
        "/api/v1/users/{id}/roles/{role_id}",
        Need::Global(&["user.manage"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/users/{id}/roles/{role_id}",
        Need::Global(&["user.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/grants",
        Need::Scoped(&[
            "server.permissions",
            "host.permissions",
            "profile.permissions",
            "user.manage",
            "role.manage",
        ]),
    ),
    route(
        Method::POST,
        "/api/v1/grants",
        Need::Scoped(&[
            "server.permissions",
            "host.permissions",
            "profile.permissions",
            "user.manage",
            "role.manage",
        ]),
    ),
    route(
        Method::DELETE,
        "/api/v1/grants/{id}",
        Need::Scoped(&[
            "server.permissions",
            "host.permissions",
            "profile.permissions",
            "user.manage",
            "role.manage",
        ]),
    ),
    route(Method::GET, "/api/v1/jobs", Need::Global(&["jobs.manage"])),
    route(
        Method::POST,
        "/api/v1/jobs/{name}/run",
        Need::Global(&["jobs.manage"]),
    ),
    route(
        Method::PATCH,
        "/api/v1/jobs/{name}",
        Need::Global(&["jobs.manage"]),
    ),
    route(Method::GET, "/api/v1/audit", Need::Global(&["audit.read"])),
    route(Method::GET, "/api/v1/notifications", Need::Session),
    route(
        Method::POST,
        "/api/v1/notifications/read-all",
        Need::Session,
    ),
    route(
        Method::POST,
        "/api/v1/notifications/{id}/read",
        Need::Session,
    ),
    route(
        Method::GET,
        "/api/v1/admin/notification-channels",
        Need::Global(&["settings.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/admin/notification-channels",
        Need::Global(&["settings.manage"]),
    ),
    route(
        Method::PATCH,
        "/api/v1/admin/notification-channels/{id}",
        Need::Global(&["settings.manage"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/admin/notification-channels/{id}",
        Need::Global(&["settings.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/admin/notification-channels/{id}/test",
        Need::Global(&["settings.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/me/notification-channels",
        Need::Session,
    ),
    route(
        Method::POST,
        "/api/v1/me/notification-channels",
        Need::Session,
    ),
    route(
        Method::PATCH,
        "/api/v1/me/notification-channels/{id}",
        Need::Session,
    ),
    route(
        Method::DELETE,
        "/api/v1/me/notification-channels/{id}",
        Need::Session,
    ),
    route(
        Method::POST,
        "/api/v1/me/notification-channels/{id}/test",
        Need::Session,
    ),
    route(
        Method::GET,
        "/api/v1/me/notification-preferences",
        Need::Session,
    ),
    route(
        Method::PUT,
        "/api/v1/me/notification-preferences",
        Need::Session,
    ),
    route(Method::GET, "/api/openapi.json", Need::PublicBySetting),
    route(
        Method::GET,
        "/api/v1/settings",
        Need::Global(&["settings.manage"]),
    ),
    route(
        Method::PATCH,
        "/api/v1/settings",
        Need::Global(&["settings.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/admin/smtp/status",
        Need::Global(&["settings.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/admin/smtp/validate",
        Need::Global(&["settings.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/admin/smtp/test",
        Need::Global(&["settings.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/admin/smtp/outbox",
        Need::Global(&["settings.manage"]),
    ),
    route(Method::GET, "/api/v1/me/tokens", Need::Session),
    route(Method::POST, "/api/v1/me/tokens", Need::Session),
    route(Method::DELETE, "/api/v1/me/tokens/{id}", Need::Mine),
    route(
        Method::GET,
        "/api/v1/service-accounts",
        Need::Global(&["user.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/service-accounts",
        Need::Global(&["user.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/service-accounts/{id}/tokens",
        Need::Global(&["user.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/service-accounts/{id}/tokens",
        Need::Global(&["user.manage"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/service-accounts/{id}/tokens/{token_id}",
        Need::Global(&["user.manage"]),
    ),
    route(Method::GET, "/api/v1/auth/providers", Need::Public),
    route(
        Method::GET,
        "/api/v1/auth/oidc/{provider}/start",
        Need::Public,
    ),
    route(
        Method::GET,
        "/api/v1/auth/oidc/{provider}/callback",
        Need::Public,
    ),
    route(
        Method::POST,
        "/api/v1/auth/oidc/{provider}/reauth",
        Need::Session,
    ),
    route(Method::GET, "/api/v1/me/identities", Need::Session),
    route(
        Method::POST,
        "/api/v1/me/identities/{provider}/link",
        Need::Session,
    ),
    route(Method::DELETE, "/api/v1/me/identities/{id}", Need::Session),
    route(
        Method::GET,
        "/api/v1/identity-providers",
        Need::Global(&["settings.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/identity-providers",
        Need::Global(&["settings.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/identity-providers/{id}",
        Need::Global(&["settings.manage"]),
    ),
    route(
        Method::PUT,
        "/api/v1/identity-providers/{id}",
        Need::Global(&["settings.manage"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/identity-providers/{id}",
        Need::Global(&["settings.manage"]),
    ),
    route(Method::POST, "/api/v1/auth/forgot", Need::Public),
    route(Method::POST, "/api/v1/auth/register", Need::Public),
    route(Method::POST, "/api/v1/auth/verify-email", Need::Public),
    route(
        Method::POST,
        "/api/v1/auth/verify-email/resend",
        Need::Public,
    ),
    route(Method::POST, "/api/v1/me/email", Need::Session),
    route(
        Method::GET,
        "/api/v1/invitations",
        Need::Global(&["user.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/invitations",
        Need::Global(&["user.manage"]),
    ),
    route(Method::POST, "/api/v1/invitations/accept", Need::Public),
    route(
        Method::POST,
        "/api/v1/invitations/{id}/resend",
        Need::Global(&["user.manage"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/invitations/{id}",
        Need::Global(&["user.manage"]),
    ),
    route(Method::GET, "/api/ws", Need::Session),
    route(
        Method::POST,
        "/api/v1/hosts/enrollments",
        Need::Global(&["host.enroll"]),
    ),
    route(
        Method::POST,
        "/api/v1/hosts/{id}/disable",
        Need::Scoped(&["host.manage"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/hosts/{id}",
        Need::Scoped(&["host.manage"]),
    ),
    route(Method::GET, "/api/v1/hosts", Need::Scoped(&["host.view"])),
    route(
        Method::GET,
        "/api/v1/hosts/{id}",
        Need::Scoped(&["host.view"]),
    ),
    route(
        Method::GET,
        "/api/v1/hosts/{id}/metrics",
        Need::Scoped(&["host.view"]),
    ),
    route(
        Method::PATCH,
        "/api/v1/hosts/{id}",
        Need::Scoped(&["host.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/hosts/{id}/permissions",
        Need::Scoped(&["host.view"]),
    ),
    route(
        Method::GET,
        "/api/v1/hosts/{id}/allotment",
        Need::Scoped(&["host.view"]),
    ),
    route(
        Method::PUT,
        "/api/v1/hosts/{id}/allotment",
        Need::Scoped(&["host.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/servers/{id}/watch",
        Need::Scoped(&["server.view"]),
    ),
    route(
        Method::PUT,
        "/api/v1/servers/{id}/watch",
        Need::Scoped(&["server.view"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/servers/{id}/watch",
        Need::Scoped(&["server.view"]),
    ),
    route(
        Method::GET,
        "/api/v1/hosts/{id}/watch",
        Need::Scoped(&["host.view"]),
    ),
    route(
        Method::PUT,
        "/api/v1/hosts/{id}/watch",
        Need::Scoped(&["host.view"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/hosts/{id}/watch",
        Need::Scoped(&["host.view"]),
    ),
    route(
        Method::GET,
        "/api/v1/activity",
        Need::Scoped(&["server.view", "host.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/activity/{id}",
        Need::Scoped(&["server.view", "host.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/activity/{id}/cancel",
        Need::Scoped(&[
            "server.stop",
            "server.edit",
            "server.delete",
            "server.backup",
            "server.files.write",
            "host.manage",
        ]),
    ),
    route(
        Method::POST,
        "/api/v1/activity/{id}/steam-guard",
        Need::Scoped(&["server.view"]),
    ),
    route(Method::GET, "/api/v1/games", Need::Global(&["game.view"])),
    route(
        Method::POST,
        "/api/v1/games",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/games/{id}",
        Need::Global(&["game.view"]),
    ),
    route(
        Method::PATCH,
        "/api/v1/games/{id}",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/games/{id}",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/games/{id}/versions",
        Need::Global(&["game.view"]),
    ),
    route(
        Method::GET,
        "/api/v1/games/{id}/images/{kind}",
        Need::Global(&["game.view"]),
    ),
    route(
        Method::PUT,
        "/api/v1/games/{id}/images/{kind}",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/games/{id}/images/{kind}",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/games/{id}/files",
        Need::Global(&["game.view"]),
    ),
    route(
        Method::POST,
        "/api/v1/games/{id}/files",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::PATCH,
        "/api/v1/games/{id}/files/{file_id}",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/games/{id}/files/{file_id}",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/games/{id}/version-check",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::PUT,
        "/api/v1/games/{id}/version-check",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/games/{id}/version-check/test",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/games/{id}/catalog-link/preview",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/games/{id}/catalog-link",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/games/{id}/catalog-link",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/games/{id}/discovery",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/games/{id}/discovery/scan",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/games/{id}/discovery/{report_id}/preview",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/games/{id}/discovery/{report_id}/accept",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/games/{id}/discovery/{report_id}/dismiss",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/profiles",
        Need::Scoped(&["profile.view"]),
    ),
    route(
        Method::POST,
        "/api/v1/profiles",
        Need::Global(&["profile.edit", "game.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/profiles/preview",
        Need::Global(&["game.view"]),
    ),
    route(
        Method::GET,
        "/api/v1/profiles/{id}",
        Need::Scoped(&["profile.view"]),
    ),
    route(
        Method::PATCH,
        "/api/v1/profiles/{id}",
        Need::Scoped(&["profile.edit", "game.manage"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/profiles/{id}",
        Need::Scoped(&["profile.edit", "game.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/profiles/{id}/clone",
        Need::Scoped(&["profile.view"]),
    ),
    route(
        Method::POST,
        "/api/v1/catalog/steam/sync",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/catalog/steam/check/{game_id}",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/catalog/steam/failures",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/catalog/steam/failures/{app_id}",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/catalog/changes",
        Need::PublicBySetting,
    ),
    route(Method::GET, "/api/v1/catalog/export", Need::PublicBySetting),
    route(
        Method::POST,
        "/api/v1/catalog/import",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/catalog/builtins",
        Need::Global(&["game.view"]),
    ),
    route(
        Method::POST,
        "/api/v1/catalog/builtins/{id}",
        Need::Global(&["game.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/profiles/{id}/export",
        Need::Scoped(&["profile.view"]),
    ),
    route(
        Method::GET,
        "/api/v1/games/{id}/export",
        Need::Global(&["game.view"]),
    ),
    route(
        Method::GET,
        "/api/v1/games/export.csv",
        Need::Global(&["game.view"]),
    ),
    route(
        Method::POST,
        "/api/v1/portable/import",
        Need::Global(&["game.manage", "profile.edit"]),
    ),
    route(
        Method::GET,
        "/api/v1/servers",
        Need::Scoped(&["server.view"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers",
        Need::Scoped(&["server.create"]),
    ),
    route(
        Method::GET,
        "/api/v1/servers/{id}",
        Need::Scoped(&["server.view"]),
    ),
    route(
        Method::PATCH,
        "/api/v1/servers/{id}",
        Need::Scoped(&["server.edit"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/servers/{id}",
        Need::Scoped(&["server.delete"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/install",
        Need::Scoped(&["server.edit"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/update",
        Need::Scoped(&["server.edit"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/rollback",
        Need::Scoped(&["server.edit"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/start",
        Need::Scoped(&["server.start"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/stop",
        Need::Scoped(&["server.stop"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/restart",
        Need::Scoped(&["server.start", "server.stop"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/kill",
        Need::Scoped(&["server.stop"]),
    ),
    route(
        Method::PUT,
        "/api/v1/servers/{id}/secrets/{kind}",
        Need::Scoped(&["server.edit"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/favorite",
        Need::Scoped(&["server.view"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/servers/{id}/favorite",
        Need::Scoped(&["server.view"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/owner",
        Need::Scoped(&["server.view"]),
    ),
    route(
        Method::GET,
        "/api/v1/servers/{id}/effective-config",
        Need::Scoped(&["server.view"]),
    ),
    route(
        Method::GET,
        "/api/v1/servers/{id}/permissions",
        Need::Scoped(&["server.view"]),
    ),
    route(
        Method::GET,
        "/api/v1/servers/create-options",
        Need::Scoped(&["server.create"]),
    ),
    route(
        Method::GET,
        "/api/v1/servers/{id}/console",
        Need::Scoped(&["server.console.read"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/console",
        Need::Scoped(&["server.console.write"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/rcon",
        Need::Scoped(&["server.console.write"]),
    ),
    route(
        Method::PATCH,
        "/api/v1/servers/{id}/ports",
        Need::Scoped(&["server.edit"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/reachability",
        Need::Scoped(&["server.edit"]),
    ),
    route(Method::GET, "/api/v1/steam-accounts", Need::Session),
    route(Method::POST, "/api/v1/steam-accounts", Need::Session),
    route(Method::GET, "/api/v1/steam-accounts/{id}", Need::Session),
    route(Method::PATCH, "/api/v1/steam-accounts/{id}", Need::Session),
    route(Method::DELETE, "/api/v1/steam-accounts/{id}", Need::Session),
    route(
        Method::GET,
        "/api/v1/servers/{id}/steam-account",
        Need::Session,
    ),
    route(
        Method::PUT,
        "/api/v1/servers/{id}/steam-account",
        Need::Session,
    ),
    route(Method::GET, "/api/v1/dashboard/summary", Need::Session),
    route(
        Method::GET,
        "/api/v1/servers/{id}/logs",
        Need::Scoped(&["server.files.read", "server.console.read"]),
    ),
    route(
        Method::GET,
        "/api/v1/servers/{id}/logs/download",
        Need::Scoped(&["server.files.read", "server.console.read"]),
    ),
    route(
        Method::GET,
        "/api/v1/servers/{id}/metrics",
        Need::Scoped(&["server.view"]),
    ),
    route(
        Method::GET,
        "/api/v1/servers/{id}/backups",
        Need::Scoped(&["server.backup"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/backups",
        Need::Scoped(&["server.backup"]),
    ),
    route(
        Method::GET,
        "/api/v1/servers/{id}/backup-settings",
        Need::Scoped(&["server.backup"]),
    ),
    route(
        Method::PUT,
        "/api/v1/servers/{id}/backup-settings",
        Need::Scoped(&["server.backup"]),
    ),
    route(
        Method::GET,
        "/api/v1/backups",
        Need::Scoped(&["server.backup"]),
    ),
    route(
        Method::GET,
        "/api/v1/backups/{id}",
        Need::Scoped(&["server.backup"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/backups/{id}",
        Need::Scoped(&["server.backup"]),
    ),
    route(
        Method::POST,
        "/api/v1/backups/{id}/restore",
        Need::Scoped(&["server.backup"]),
    ),
    route(
        Method::GET,
        "/api/v1/backups/{id}/download",
        Need::Scoped(&["server.backup"]),
    ),
    route(
        Method::GET,
        "/api/v1/servers/{id}/mods",
        Need::Scoped(&["server.view"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/mods",
        Need::Scoped(&["server.files.write"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/mods/update",
        Need::Scoped(&["server.files.write"]),
    ),
    route(
        Method::PATCH,
        "/api/v1/servers/{id}/mods/{mod_id}",
        Need::Scoped(&["server.files.write"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/servers/{id}/mods/{mod_id}",
        Need::Scoped(&["server.files.write"]),
    ),
    route(
        Method::GET,
        "/api/v1/servers/{id}/files",
        Need::Scoped(&["server.files.read"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/servers/{id}/files",
        Need::Scoped(&["server.files.write"]),
    ),
    route(
        Method::GET,
        "/api/v1/servers/{id}/files/content",
        Need::Scoped(&["server.files.read"]),
    ),
    route(
        Method::PUT,
        "/api/v1/servers/{id}/files/content",
        Need::Scoped(&["server.files.write"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/files/transfers",
        Need::Scoped(&["server.files.read"]),
    ),
    route(
        Method::GET,
        "/api/v1/servers/{id}/files/download",
        Need::Scoped(&["server.files.read"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/files/upload",
        Need::Scoped(&["server.files.write"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/files/rename",
        Need::Scoped(&["server.files.write"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/files/mkdir",
        Need::Scoped(&["server.files.write"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/files/repair-permissions",
        Need::Scoped(&["server.files.write"]),
    ),
    route(
        Method::GET,
        "/api/v1/servers/{id}/schedules",
        Need::Scoped(&["server.view"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/schedules",
        Need::Scoped(&["server.view"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/schedule-preview",
        Need::Scoped(&["server.view"]),
    ),
    route(
        Method::GET,
        "/api/v1/servers/{id}/schedules/{schedule_id}",
        Need::Scoped(&["server.view"]),
    ),
    route(
        Method::PUT,
        "/api/v1/servers/{id}/schedules/{schedule_id}",
        Need::Scoped(&["server.view"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/servers/{id}/schedules/{schedule_id}",
        Need::Scoped(&["server.view"]),
    ),
    route(
        Method::POST,
        "/api/v1/servers/{id}/schedules/{schedule_id}/run",
        Need::Scoped(&["server.view"]),
    ),
    route(
        Method::GET,
        "/api/v1/servers/{id}/schedules/{schedule_id}/runs",
        Need::Scoped(&["server.view"]),
    ),
    route(Method::GET, "/api/v1/me/currency", Need::Session),
    route(
        Method::POST,
        "/api/v1/users/{id}/currency/adjust",
        Need::Global(&["user.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/games/{id}/currency-cost",
        Need::Global(&["game.view"]),
    ),
    route(
        Method::PUT,
        "/api/v1/games/{id}/currency-cost",
        Need::Global(&["game.manage"]),
    ),
    route(Method::GET, "/api/v1/me/preferences", Need::Session),
    route(Method::PATCH, "/api/v1/me/preferences", Need::Session),
    route(Method::PATCH, "/api/v1/me/profile", Need::Session),
    route(Method::PUT, "/api/v1/me/avatar", Need::Session),
    route(Method::DELETE, "/api/v1/me/avatar", Need::Session),
    route(Method::GET, "/api/v1/users/{id}/avatar", Need::Session),
    route(Method::GET, "/api/v1/me/sessions", Need::Session),
    route(Method::DELETE, "/api/v1/me/sessions/{id}", Need::Session),
    route(Method::GET, "/api/v1/users", Need::Global(&["user.manage"])),
    route(Method::GET, "/api/v1/users/lookup", Need::Session),
    route(
        Method::GET,
        "/api/v1/users/{id}",
        Need::Global(&["user.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/users/{id}/disable",
        Need::Global(&["user.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/users/{id}/enable",
        Need::Global(&["user.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/ip-rules",
        Need::Global(&["settings.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/ip-rules",
        Need::Global(&["settings.manage"]),
    ),
    route(
        Method::DELETE,
        "/api/v1/ip-rules/{id}",
        Need::Global(&["settings.manage"]),
    ),
    route(
        Method::GET,
        "/api/v1/updates/status",
        Need::Global(&["system.update"]),
    ),
    route(
        Method::POST,
        "/api/v1/updates/check",
        Need::Global(&["system.update"]),
    ),
    route(
        Method::POST,
        "/api/v1/updates/apply",
        Need::Global(&["system.update"]),
    ),
    route(
        Method::POST,
        "/api/v1/updates/rollback",
        Need::Global(&["system.update"]),
    ),
    route(
        Method::POST,
        "/api/v1/updates/restores/{id}/dismiss",
        Need::Global(&["system.update"]),
    ),
    route(
        Method::GET,
        "/api/v1/updates/woven-auto-rollout",
        Need::Global(&["system.update"]),
    ),
    route(
        Method::POST,
        "/api/v1/updates/woven-auto-rollout/resume",
        Need::Global(&["system.update"]),
    ),
    route(
        Method::POST,
        "/api/v1/updates/woven-auto-rollout/cancel",
        Need::Global(&["system.update"]),
    ),
    route(
        Method::GET,
        "/api/v1/updates/woven-bundle",
        Need::Global(&["system.update"]),
    ),
    route(
        Method::GET,
        "/api/v1/hosts/woven-installers",
        Need::Global(&["host.enroll"]),
    ),
    route(
        Method::GET,
        "/api/v1/hosts/woven-installers/{name}",
        Need::Global(&["host.enroll"]),
    ),
    route(
        Method::POST,
        "/api/v1/hosts/woven-update",
        Need::Scoped(&["host.manage"]),
    ),
    route(
        Method::POST,
        "/api/v1/hosts/{id}/woven-update",
        Need::Scoped(&["host.manage"]),
    ),
];
