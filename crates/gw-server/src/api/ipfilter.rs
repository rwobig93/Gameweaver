//! IP allow and deny rules under `/api/v1/ip-rules`, for holders of `settings.manage`.
//!
//! Every change is audited and applies at once. A change that would refuse the caller's own
//! address, as the server resolves it, is refused with 409 `ip_rule_locks_out_caller` unless
//! the request confirms it (`confirm_lockout`). Local clients are never refused, so a change
//! made from the server host itself needs no confirmation.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use gw_db::DbError;
use gw_db::repo::ip_rules::{
    IpRuleEntry, IpRuleRepo, IpRuleRow, SOURCE_AUTO, SOURCE_MANUAL, SqlIpRuleRepo,
};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::auth::stepup::{OperationGroup, require_fresh_mfa};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::http::ipfilter::{self, MAX_MANUAL_RULES, RuleAction, RuleSet, Verdict};
use crate::jobs::clock::stamp;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authorized, Authz, Policy, Routes, verb};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list, create, remove), components(schemas(IpRuleSource)))]
pub(super) struct Doc;

/// Error code of a change that would refuse the caller's own address.
pub const LOCKS_OUT_CALLER: &str = "ip_rule_locks_out_caller";
/// Error code of a rule that already exists.
pub const RULE_EXISTS: &str = "ip_rule_exists";
/// Error code of a rule past [`MAX_MANUAL_RULES`].
pub const RULE_LIMIT: &str = "ip_rule_limit";

const MAX_REASON_CHARS: usize = 256;
const MIN_EXPIRY_SECS: u64 = 60;
const MAX_EXPIRY_SECS: u64 = 31_536_000;

/// Routes of the IP rules.
pub fn routes() -> Routes {
    Routes::new()
        .get(
            "/v1/ip-rules",
            list,
            Policy::Global(crate::rbac::catalog::Verb::SettingsManage),
        )
        .post(
            "/v1/ip-rules",
            create,
            Policy::Global(crate::rbac::catalog::Verb::SettingsManage),
        )
        .delete(
            "/v1/ip-rules/{id}",
            remove,
            Policy::Global(crate::rbac::catalog::Verb::SettingsManage),
        )
}

/// What a rule does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
enum IpRuleAction {
    /// Let the addresses in; any allow rule turns on allowlist mode.
    Allow,
    /// Refuse the addresses.
    Deny,
}

impl From<IpRuleAction> for RuleAction {
    fn from(action: IpRuleAction) -> Self {
        match action {
            IpRuleAction::Allow => Self::Allow,
            IpRuleAction::Deny => Self::Deny,
        }
    }
}

/// Who added a rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
enum IpRuleSource {
    /// A person or the recovery CLI.
    Manual,
    /// The server, after repeated failed sign-ins or registrations.
    Auto,
}

impl IpRuleSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Manual => SOURCE_MANUAL,
            Self::Auto => SOURCE_AUTO,
        }
    }
}

/// One rule.
#[derive(Debug, Serialize, ToSchema)]
struct IpRuleView {
    /// Rule id.
    id: String,
    /// The normalized address or range, such as `192.0.2.0/24`.
    cidr: String,
    /// `allow` or `deny`.
    action: String,
    /// `manual` or `auto`.
    source: String,
    /// Why the rule exists.
    reason: String,
    /// The rule stops applying at this time, RFC 3339 UTC; null never expires.
    #[schema(required = true)]
    expires_at: Option<String>,
    /// The account that added the rule; null for automatic rules, the recovery CLI and
    /// deleted accounts.
    #[schema(required = true)]
    created_by: Option<String>,
    /// Username of `created_by`.
    #[schema(required = true)]
    created_by_name: Option<String>,
    /// When the rule was added; for an automatic rule, when its current block started.
    created_at: String,
    /// Requests the rule decided; updated every few seconds.
    hits: i64,
    /// Whether the rule applies now; false once it expired.
    active: bool,
}

impl IpRuleView {
    fn new(entry: IpRuleEntry, now: Timestamp) -> Self {
        let rule = entry.rule;
        let active = rule
            .expires_at
            .as_deref()
            .is_none_or(|at| at.parse::<Timestamp>().map_or(true, |at| at > now));
        Self {
            id: rule.id,
            cidr: rule.cidr,
            action: rule.action,
            source: rule.source,
            reason: rule.reason,
            expires_at: rule.expires_at,
            created_by: rule.created_by,
            created_by_name: entry.created_by_name,
            created_at: rule.created_at,
            hits: rule.hits,
            active,
        }
    }
}

/// The rules and how they treat the caller.
#[derive(Debug, Serialize, ToSchema)]
struct IpRuleListing {
    /// The matching rules, oldest first.
    rules: Vec<IpRuleView>,
    /// Whether `security.ip_rules.enabled` is on; when off no rule applies.
    enabled: bool,
    /// Whether an active allow rule exists, so only allowed addresses get in.
    allowlist_mode: bool,
    /// The caller's address as the server resolves it.
    your_ip: String,
    /// Whether the caller is a local client, which no rule refuses.
    your_ip_local: bool,
    /// Requests from local clients in the last hour that the rules did not apply to. A
    /// high count means a proxy on this host hides the visitors' addresses.
    local_bypassed_last_hour: u64,
}

/// Filters of the listing.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct ListQuery {
    /// Only rules with this action.
    #[serde(default)]
    action: Option<IpRuleAction>,
    /// Only rules from this source.
    #[serde(default)]
    source: Option<IpRuleSource>,
}

/// The rules, the caller's own address and whether allowlist mode is on. Needs
/// `settings.manage`.
#[utoipa::path(
    get,
    path = "/api/v1/ip-rules",
    operation_id = "ip_rules_list",
    tag = "ip-rules",
    security(("session_cookie" = [])),
    params(ListQuery),
    responses(
        (status = 200, description = "The rules", body = IpRuleListing),
        BadRequest,
        Unauthorized,
        Forbidden,
    ),
)]
async fn list(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(_, _): Authorized<verb::SettingsManage>,
    Query(query): Query<ListQuery>,
) -> Result<Json<IpRuleListing>, ApiError> {
    let entries = repo(&state)?.list().await.map_err(ApiError::internal)?;
    let now = state.ip_filter.now();
    let rules = RuleSet::from_rows(entries.iter().map(|e| &e.rule));
    let action = query.action.map(|a| RuleAction::from(a).as_str());
    let source = query.source.map(IpRuleSource::as_str);
    Ok(Json(IpRuleListing {
        allowlist_mode: rules.allowlist_mode(now),
        enabled: ipfilter::enabled(state.settings.as_deref()),
        your_ip: ip.addr.to_canonical().to_string(),
        your_ip_local: ipfilter::is_local(&ip),
        local_bypassed_last_hour: state.ip_filter.local_bypassed(),
        rules: entries
            .into_iter()
            .filter(|e| action.is_none_or(|a| e.rule.action == a))
            .filter(|e| source.is_none_or(|s| e.rule.source == s))
            .map(|e| IpRuleView::new(e, now))
            .collect(),
    }))
}

/// A new manual rule.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct NewIpRule {
    /// An IPv4 or IPv6 address, or a CIDR range such as `192.0.2.0/24`. Host bits are
    /// cleared and IPv4-mapped IPv6 is stored as IPv4.
    cidr: String,
    /// `allow` or `deny`.
    action: IpRuleAction,
    /// Why, up to 256 characters.
    #[serde(default)]
    reason: String,
    /// Seconds until the rule expires, 60 to 31,536,000; omitted or null never expires.
    #[serde(default)]
    expires_in_secs: Option<u64>,
    /// Add the rule even though it refuses the caller's own address.
    #[serde(default)]
    confirm_lockout: bool,
}

/// Add a manual rule. Needs `settings.manage`; audited. An automatic block of the same
/// range is replaced. 409 `ip_rule_exists` when the range already has a manual rule with
/// this action, 409 `ip_rule_limit` past 1,000 manual rules, and 409
/// `ip_rule_locks_out_caller` when the rule would refuse the caller and `confirm_lockout`
/// is not set. Needs a fresh second factor like the other account-admission changes.
#[utoipa::path(
    post,
    path = "/api/v1/ip-rules",
    operation_id = "ip_rules_create",
    tag = "ip-rules",
    security(("session_cookie" = [])),
    request_body = NewIpRule,
    responses(
        (status = 201, description = "The new rule", body = IpRuleView),
        BadRequest,
        Unauthorized,
        Forbidden,
        Conflict,
    ),
)]
async fn create(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::SettingsManage>,
    JsonBody(body): JsonBody<NewIpRule>,
) -> Result<(StatusCode, Json<IpRuleView>), ApiError> {
    require_fresh_mfa(&state, &authz, OperationGroup::UsersRoles).await?;
    let net = ipfilter::parse_cidr(&body.cidr).map_err(ApiError::Validation)?;
    let reason = body.reason.trim().to_owned();
    if reason.chars().count() > MAX_REASON_CHARS || reason.chars().any(char::is_control) {
        return Err(ApiError::Validation(
            "the reason must be plain text of at most 256 characters".into(),
        ));
    }
    if body
        .expires_in_secs
        .is_some_and(|s| !(MIN_EXPIRY_SECS..=MAX_EXPIRY_SECS).contains(&s))
    {
        return Err(ApiError::Validation(
            "the expiry must be 60 to 31,536,000 seconds".into(),
        ));
    }
    let repo = repo(&state)?;
    if repo
        .count(SOURCE_MANUAL)
        .await
        .map_err(ApiError::internal)?
        >= MAX_MANUAL_RULES
    {
        return Err(ApiError::Coded {
            status: StatusCode::CONFLICT,
            code: RULE_LIMIT,
            message: "there are already 1,000 manual rules; remove some or use wider ranges".into(),
        });
    }
    let now = state.ip_filter.now();
    let action = RuleAction::from(body.action);
    let row = IpRuleRow {
        id: gw_db::new_id(),
        cidr: net.to_string(),
        action: action.as_str().to_owned(),
        source: SOURCE_MANUAL.to_owned(),
        reason,
        expires_at: body.expires_in_secs.map(|secs| {
            let length = jiff::SignedDuration::from_secs(i64::try_from(secs).unwrap_or(i64::MAX));
            stamp(now.checked_add(length).unwrap_or(Timestamp::MAX))
        }),
        created_by: authz.account_id().map(str::to_owned),
        created_at: stamp(now),
        hits: 0,
    };

    let entries = repo.list().await.map_err(ApiError::internal)?;
    let after: Vec<&IpRuleRow> = entries
        .iter()
        .map(|e| &e.rule)
        .filter(|r| !(r.cidr == row.cidr && r.action == row.action))
        .chain(std::iter::once(&row))
        .collect();
    let confirmed = guard_lockout(&entries, after, &ip, now, body.confirm_lockout)?;

    let (tx_repo, insert) = (repo.clone(), row.clone());
    let stored = state
        .db()?
        .tx(move |tx| {
            Box::pin(async move {
                match tx_repo.find_in(tx, &insert.cidr, &insert.action).await? {
                    Some(existing) if existing.source == SOURCE_AUTO => {
                        tx_repo.delete_in(tx, &existing.id).await?;
                    }
                    Some(_) => return Ok(false),
                    None => {}
                }
                tx_repo.insert_in(tx, &insert).await?;
                Ok(true)
            })
        })
        .await;
    match stored {
        Ok(true) => {}
        Ok(false) | Err(DbError::Conflict) => {
            return Err(ApiError::Coded {
                status: StatusCode::CONFLICT,
                code: RULE_EXISTS,
                message: format!("{} already has a {} rule", row.cidr, row.action),
            });
        }
        Err(error) => return Err(ApiError::internal(error)),
    }

    let event = AuditEvent::new("ip_rule.create", audit_actor(&authz))
        .target("ip_rule", &row.id)
        .ip(ip.addr)
        .changes(json!({
            "cidr": row.cidr,
            "action": row.action,
            "reason": row.reason,
            "expires_at": row.expires_at,
        }))
        .summary(rule_summary("added", &row.action, &row.cidr, confirmed));
    state.auth.audit(event);
    reload(&state).await;
    let summary = format!("IP rule added: {} {}", row.action, row.cidr);
    super::settings::notify_admins(&state, &audit_actor(&authz).display(), &[&summary]).await;
    let view = IpRuleView::new(
        IpRuleEntry {
            rule: row,
            created_by_name: authz_name(&authz),
        },
        now,
    );
    Ok((StatusCode::CREATED, Json(view)))
}

/// Options of a removal.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct RemoveQuery {
    /// Remove the rule even though the caller's own address is refused afterward.
    #[serde(default)]
    confirm_lockout: bool,
}

/// Remove a rule, manual or automatic. Needs `settings.manage`; audited. 409
/// `ip_rule_locks_out_caller` when removing it would refuse the caller (an allow rule
/// covering the caller while other allow rules remain) and `confirm_lockout` is not set.
#[utoipa::path(
    delete,
    path = "/api/v1/ip-rules/{id}",
    operation_id = "ip_rules_delete",
    tag = "ip-rules",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Rule id"), RemoveQuery),
    responses(
        (status = 204, description = "Removed"),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn remove(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::SettingsManage>,
    Path(id): Path<String>,
    Query(query): Query<RemoveQuery>,
) -> Result<StatusCode, ApiError> {
    require_fresh_mfa(&state, &authz, OperationGroup::UsersRoles).await?;
    let repo = repo(&state)?;
    let entries = repo.list().await.map_err(ApiError::internal)?;
    let Some(rule) = entries
        .iter()
        .find(|e| e.rule.id == id)
        .map(|e| e.rule.clone())
    else {
        return Err(ApiError::not_found("no such rule"));
    };
    let now = state.ip_filter.now();
    let after: Vec<&IpRuleRow> = entries
        .iter()
        .map(|e| &e.rule)
        .filter(|r| r.id != id)
        .collect();
    let confirmed = guard_lockout(&entries, after, &ip, now, query.confirm_lockout)?;
    let (tx_repo, target) = (repo.clone(), id.clone());
    let deleted = state
        .db()?
        .tx(move |tx| Box::pin(async move { tx_repo.delete_in(tx, &target).await }))
        .await
        .map_err(ApiError::internal)?;
    if !deleted {
        return Err(ApiError::not_found("no such rule"));
    }
    let event = AuditEvent::new("ip_rule.delete", audit_actor(&authz))
        .target("ip_rule", &id)
        .ip(ip.addr)
        .changes(json!({
            "cidr": rule.cidr,
            "action": rule.action,
            "source": rule.source,
        }))
        .summary(rule_summary("removed", &rule.action, &rule.cidr, confirmed));
    state.auth.audit(event);
    reload(&state).await;
    let summary = format!("IP rule removed: {} {}", rule.action, rule.cidr);
    super::settings::notify_admins(&state, &audit_actor(&authz).display(), &[&summary]).await;
    Ok(StatusCode::NO_CONTENT)
}

fn rule_summary(verb: &str, action: &str, cidr: &str, confirmed: bool) -> String {
    let note = if confirmed {
        "; confirmed although it refuses the caller's own address"
    } else {
        ""
    };
    format!("{verb} the {action} rule for {cidr}{note}")
}

fn repo(state: &AppState) -> Result<SqlIpRuleRepo, ApiError> {
    Ok(SqlIpRuleRepo::new(state.db()?.clone()))
}

fn authz_name(authz: &Authz) -> Option<String> {
    match audit_actor(authz) {
        crate::audit::AuditActor::User { username, .. } => Some(username),
        crate::audit::AuditActor::Service { name, .. } => Some(name),
        _ => None,
    }
}

/// Refuse a change that turns the caller from admitted to refused unless `confirmed`;
/// returns whether such a change was confirmed.
fn guard_lockout(
    before: &[IpRuleEntry],
    after: Vec<&IpRuleRow>,
    caller: &ClientIp,
    now: Timestamp,
    confirmed: bool,
) -> Result<bool, ApiError> {
    let was = RuleSet::from_rows(before.iter().map(|e| &e.rule)).verdict(caller, now);
    let will = RuleSet::from_rows(after).verdict(caller, now);
    if was.blocks() || !will.blocks() {
        return Ok(false);
    }
    if confirmed {
        return Ok(true);
    }
    let why = match will {
        Verdict::NotAllowed => "no allow rule would cover it",
        _ => "a deny rule would cover it",
    };
    Err(ApiError::Coded {
        status: StatusCode::CONFLICT,
        code: LOCKS_OUT_CALLER,
        message: format!(
            "this change would block your own address {} because {why}; confirm to go ahead, \
             and keep `gw-server ip-rules` on the server host for recovery",
            caller.addr.to_canonical()
        ),
    })
}

/// Apply a committed change now; on failure the periodic refresh applies it.
async fn reload(state: &AppState) {
    let Some(db) = state.db.as_ref() else {
        return;
    };
    if let Err(error) = state.ip_filter.reload(db).await {
        tracing::warn!(%error, "cannot reload the IP rules after a change");
    }
}
