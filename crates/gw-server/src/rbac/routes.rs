//! The route table: every route is registered with its [`Policy`], and a guard on the
//! router enforces the table before any handler runs.
//!
//! Features build their routes with [`Routes`] instead of a bare `axum::Router`, so a route
//! cannot be added without a policy. The guard refuses a matched route that is missing from
//! the table, so a route added around the builder is denied rather than served.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::Router;
use axum::extract::{MatchedPath, Request, State};
use axum::handler::Handler;
use axum::http::{Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, delete, get, patch, post, put};

use super::policy::{self, Decision, Policy};
use super::principal::Authz;
use crate::app::AppState;
use crate::audit::{AuditEvent, AuditOutcome};
use crate::auth::mfa;
use crate::error::ApiError;

/// One registered route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteSpec {
    /// HTTP method.
    pub method: Method,
    /// Full path pattern as the router matches it, such as `/api/v1/roles/{id}`.
    pub path: String,
    /// How the route is authorized.
    pub policy: Policy,
}

/// Every registered route and its policy.
#[derive(Debug, Default, Clone)]
pub struct RouteTable {
    specs: Vec<RouteSpec>,
    index: HashMap<(Method, String), Policy>,
    paths: HashSet<String>,
}

impl RouteTable {
    fn new(specs: Vec<RouteSpec>) -> Self {
        let index = specs
            .iter()
            .map(|s| ((s.method.clone(), s.path.clone()), s.policy))
            .collect();
        let paths = specs.iter().map(|s| s.path.clone()).collect();
        Self {
            specs,
            index,
            paths,
        }
    }

    /// Every route, in registration order.
    pub fn specs(&self) -> &[RouteSpec] {
        &self.specs
    }

    /// The policy of `method` on the path pattern `path`.
    pub fn policy(&self, method: &Method, path: &str) -> Option<Policy> {
        self.index.get(&(method.clone(), path.to_owned())).copied()
    }

    /// Whether any method is registered on the path pattern `path`.
    pub fn has_path(&self, path: &str) -> bool {
        self.paths.contains(path)
    }
}

/// Builder for routes that each declare a [`Policy`].
#[derive(Debug)]
#[must_use]
pub struct Routes {
    router: Router<AppState>,
    specs: Vec<RouteSpec>,
}

impl Default for Routes {
    fn default() -> Self {
        Self::new()
    }
}

macro_rules! method_fn {
    ($(#[$doc:meta])* $name:ident, $method:expr, $routing:ident) => {
        $(#[$doc])*
        pub fn $name<H, T>(self, path: &'static str, handler: H, policy: Policy) -> Self
        where
            H: Handler<T, AppState>,
            T: 'static,
        {
            self.add($method, path, $routing(handler), policy)
        }
    };
}

impl Routes {
    /// No routes.
    pub fn new() -> Self {
        Self {
            router: Router::new(),
            specs: Vec::new(),
        }
    }

    method_fn!(
        /// `GET` (and `HEAD`) on `path`.
        get,
        Method::GET,
        get
    );
    method_fn!(
        /// `POST` on `path`.
        post,
        Method::POST,
        post
    );
    method_fn!(
        /// `PUT` on `path`.
        put,
        Method::PUT,
        put
    );
    method_fn!(
        /// `PATCH` on `path`.
        patch,
        Method::PATCH,
        patch
    );
    method_fn!(
        /// `DELETE` on `path`.
        delete,
        Method::DELETE,
        delete
    );

    fn add(
        mut self,
        method: Method,
        path: &'static str,
        handler: MethodRouter<AppState>,
        policy: Policy,
    ) -> Self {
        self.router = self.router.route(path, handler);
        self.specs.push(RouteSpec {
            method,
            path: path.to_owned(),
            policy,
        });
        self
    }

    /// Add every route of `other`.
    pub fn merge(mut self, other: Self) -> Self {
        self.router = self.router.merge(other.router);
        self.specs.extend(other.specs);
        self
    }

    /// Mount `inner` under `prefix`, keeping its fallback for unmatched paths below it.
    pub fn nest(mut self, prefix: &'static str, inner: Self) -> Self {
        self.router = self.router.nest(prefix, inner.router);
        self.specs.extend(inner.specs.into_iter().map(|mut spec| {
            spec.path = format!("{prefix}{}", spec.path);
            spec
        }));
        self
    }

    /// Answer unmatched paths with `handler`. The fallback runs without authorization and
    /// must not reveal anything.
    pub fn fallback<H, T>(mut self, handler: H) -> Self
    where
        H: Handler<T, AppState>,
        T: 'static,
    {
        self.router = self.router.fallback(handler);
        self
    }

    /// The router, still without the guard, and its route table.
    pub fn into_parts(self) -> (Router<AppState>, RouteTable) {
        (self.router, RouteTable::new(self.specs))
    }

    /// The route table.
    pub fn table(&self) -> RouteTable {
        RouteTable::new(self.specs.clone())
    }
}

/// State of the guard middleware.
#[derive(Debug, Clone)]
pub struct Guard {
    state: AppState,
    table: Arc<RouteTable>,
}

impl Guard {
    /// Record a refusal of the route's policy. Handler-level refusals that name an action are
    /// audited where they happen.
    fn audit_denied(
        &self,
        authz: &Authz,
        method: &Method,
        path: &str,
        parts: &axum::http::request::Parts,
        error: &ApiError,
    ) {
        let mut event = AuditEvent::new("authz.denied", super::manage::audit_actor(authz))
            .outcome(AuditOutcome::Denied)
            .summary(format!("{method} {path}: {error}"));
        if let Some(axum::extract::ConnectInfo(peer)) = parts
            .extensions
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        {
            event = event.ip(self.state.client_ip.resolve(*peer, &parts.headers).addr);
        }
        self.state.auth.audit(event);
    }
}

/// Apply the guard for `table` to every route of `router`.
pub fn guarded(router: Router<AppState>, state: AppState, table: RouteTable) -> Router<AppState> {
    let guard = Guard {
        state,
        table: Arc::new(table),
    };
    router.route_layer(middleware::from_fn_with_state(guard, enforce))
}

/// Enforce the route's policy: deny by default, 401 before 403, and the session's second
/// factor before any permission.
async fn enforce(State(guard): State<Guard>, request: Request, next: Next) -> Response {
    let method = if request.method() == Method::HEAD {
        Method::GET
    } else {
        request.method().clone()
    };
    let Some(path) = request
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_owned())
    else {
        tracing::error!(%method, "request reached a route without a matched path; refusing");
        return ApiError::Forbidden("forbidden".into()).into_response();
    };
    let policy = match guard.table.policy(&method, &path) {
        Some(policy) => policy,
        None if guard.table.has_path(&path) => {
            return StatusCode::METHOD_NOT_ALLOWED.into_response();
        }
        None => {
            tracing::error!(%method, %path, "route has no authorization policy; refusing");
            return ApiError::Forbidden("forbidden".into()).into_response();
        }
    };
    if !policy.requires_principal() {
        return next.run(request).await;
    }
    let (mut parts, body) = request.into_parts();
    let authz = match Authz::resolve(&mut parts, &guard.state).await {
        Ok(authz) => authz,
        Err(error) => return error.into_response(),
    };
    // Before any permission check, so a session waiting for its second factor learns
    // nothing about what the account may do.
    match mfa::gate(&guard.state, &authz, policy.mfa_allowance()).await {
        Ok(state) => {
            parts.extensions.insert(state);
        }
        Err(error) => return error.into_response(),
    }
    let allowed = match policy {
        Policy::Public => Ok(()),
        Policy::Global(verb) => authz.authorize(verb, None),
        Policy::AnyGlobal(verbs) => {
            if verbs
                .iter()
                .any(|v| policy::decide(&authz, *v, None) == Decision::Allow)
            {
                Ok(())
            } else {
                Err(ApiError::Forbidden(format!(
                    "this action requires one of: {}",
                    verbs
                        .iter()
                        .map(|v| v.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )))
            }
        }
        Policy::Authenticated | Policy::Enrollment | Policy::SecondFactor | Policy::Scoped(_) => {
            if authz.disabled {
                Err(ApiError::Forbidden("the account is disabled".into()))
            } else {
                Ok(())
            }
        }
    };
    if let Err(error) = allowed {
        if matches!(error, ApiError::Forbidden(_)) {
            guard.audit_denied(&authz, &method, &path, &parts, &error);
        }
        return error.into_response();
    }
    next.run(Request::from_parts(parts, body)).await
}
