//! Audit trail of security-relevant actions.
//!
//! Callers record through [`AuditSink`]. [`DbAuditSink`] stores events in the database through
//! a bounded queue and a batch writer; [`LogAuditSink`] and [`StderrAuditSink`] write
//! structured lines only. Events never carry passwords, tokens or hashes: field-level
//! changes are built with [`diff`], which replaces secret values with a marker.

pub mod diff;
pub mod retention;
pub mod sink;
pub mod summary;

use std::fmt;
use std::future::Future;
use std::net::IpAddr;

pub use sink::DbAuditSink;

tokio::task_local! {
    static REQUEST_ID: String;
}

/// Run `future` with `id` as the current request id, which audit sinks attach to events that
/// carry none.
pub async fn with_request_id<F: Future>(id: String, future: F) -> F::Output {
    REQUEST_ID.scope(id, future).await
}

/// The id of the request the calling task is serving, if any.
pub fn current_request_id() -> Option<String> {
    REQUEST_ID.try_with(Clone::clone).ok()
}

/// Who performed an audited action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditActor {
    /// A signed-in account.
    User {
        /// Account id.
        id: String,
        /// Case-folded username.
        username: String,
    },
    /// A service account.
    Service {
        /// Account id.
        id: String,
        /// Account name.
        name: String,
    },
    /// A Woven host acting on its own connection.
    Woven {
        /// Host id.
        id: String,
    },
    /// The server itself, for example a scheduled job.
    System {
        /// What acted, for example `retention`.
        name: &'static str,
    },
    /// The host-local recovery CLI (`gw-server admin ...`).
    LocalCli,
    /// An unauthenticated caller, such as a failed sign-in.
    Anonymous,
}

impl AuditActor {
    /// Stable actor kind used in log lines: `user`, `service`, `woven`, `system`, `local-cli`
    /// or `anonymous`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::User { .. } => "user",
            Self::Service { .. } => "service",
            Self::Woven { .. } => "woven",
            Self::System { .. } => "system",
            Self::LocalCli => "local-cli",
            Self::Anonymous => "anonymous",
        }
    }

    /// Actor type stored in the database: `user`, `service`, `woven`, `system` or
    /// `anonymous`. The recovery CLI is stored as `system` with display `local-cli`.
    pub fn stored_type(&self) -> &'static str {
        match self {
            Self::LocalCli => "system",
            other => other.kind(),
        }
    }

    /// Account or host id, when the actor has one.
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::User { id, .. } | Self::Service { id, .. } | Self::Woven { id } => Some(id),
            Self::System { .. } | Self::LocalCli | Self::Anonymous => None,
        }
    }

    /// Human-readable name; not yet escaped.
    pub fn display(&self) -> String {
        match self {
            Self::User { username, .. } => username.clone(),
            Self::Service { name, .. } => name.clone(),
            Self::Woven { id } => format!("woven {id}"),
            Self::System { name } => (*name).to_owned(),
            Self::LocalCli => "local-cli".to_owned(),
            Self::Anonymous => "anonymous".to_owned(),
        }
    }
}

/// Result of an audited action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditOutcome {
    /// The action happened.
    Success,
    /// The caller was refused.
    Denied,
    /// The action failed.
    Error,
}

impl AuditOutcome {
    /// Stable outcome name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Denied => "denied",
            Self::Error => "error",
        }
    }
}

/// One audited action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEvent {
    /// Dotted action name, for example `auth.login`.
    pub action: &'static str,
    /// Who acted.
    pub actor: AuditActor,
    /// Target type and id, for example `("user", <id>)`.
    pub target: Option<(&'static str, String)>,
    /// Result.
    pub outcome: AuditOutcome,
    /// Client address for HTTP actions.
    pub ip: Option<IpAddr>,
    /// Short free-text detail without secrets.
    pub summary: String,
    /// Field-level before and after values built with [`diff`]; secrets are already redacted.
    pub changes: Option<serde_json::Value>,
    /// Id of the request that caused the action; filled in from the current request when unset.
    pub request_id: Option<String>,
}

impl AuditEvent {
    /// A successful `action` by `actor`.
    pub fn new(action: &'static str, actor: AuditActor) -> Self {
        Self {
            action,
            actor,
            target: None,
            outcome: AuditOutcome::Success,
            ip: None,
            summary: String::new(),
            changes: None,
            request_id: None,
        }
    }

    /// Set the target.
    #[must_use]
    pub fn target(mut self, kind: &'static str, id: impl Into<String>) -> Self {
        self.target = Some((kind, id.into()));
        self
    }

    /// Set the outcome.
    #[must_use]
    pub fn outcome(mut self, outcome: AuditOutcome) -> Self {
        self.outcome = outcome;
        self
    }

    /// Set the client address.
    #[must_use]
    pub fn ip(mut self, ip: IpAddr) -> Self {
        self.ip = Some(ip);
        self
    }

    /// Set the summary.
    #[must_use]
    pub fn summary(mut self, summary: impl Into<String>) -> Self {
        self.summary = summary.into();
        self
    }

    /// Set the field-level changes, as built by [`diff::diff`].
    #[must_use]
    pub fn changes(mut self, changes: serde_json::Value) -> Self {
        self.changes = Some(changes);
        self
    }

    /// Set the request id.
    #[must_use]
    pub fn request_id(mut self, id: impl Into<String>) -> Self {
        self.request_id = Some(id.into());
        self
    }

    /// Whether losing the event would hide a security-relevant action: refusals and every
    /// account, session, role and grant change.
    pub fn is_security(&self) -> bool {
        self.outcome != AuditOutcome::Success
            || [
                "auth.", "user.", "role.", "grant.", "token.", "mfa.", "setting.", "ip_rule.",
            ]
            .iter()
            .any(|prefix| self.action.starts_with(prefix))
    }
}

/// One line per event. Free text is `Debug`-quoted so control characters cannot forge lines.
impl fmt::Display for AuditEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "action={} outcome={} actor_type={}",
            self.action,
            self.outcome.as_str(),
            self.actor.kind()
        )?;
        if let Some(id) = self.actor.id() {
            write!(f, " actor_id={id:?} actor={:?}", self.actor.display())?;
        }
        if let Some((kind, id)) = &self.target {
            write!(f, " target_type={kind} target_id={id:?}")?;
        }
        if let Some(ip) = self.ip {
            write!(f, " ip={ip}")?;
        }
        if !self.summary.is_empty() {
            write!(f, " summary={:?}", self.summary)?;
        }
        Ok(())
    }
}

/// Destination of audit events. Recording never fails the audited action.
pub trait AuditSink: Send + Sync + fmt::Debug {
    /// Record `event`.
    fn record(&self, event: AuditEvent);
}

/// Writes events to the server log under the `gw_audit` target.
#[derive(Debug, Default, Clone, Copy)]
pub struct LogAuditSink;

impl AuditSink for LogAuditSink {
    fn record(&self, event: AuditEvent) {
        tracing::info!(target: "gw_audit", "{event}");
    }
}

/// Writes events to standard error.
#[derive(Debug, Default, Clone, Copy)]
pub struct StderrAuditSink;

impl AuditSink for StderrAuditSink {
    fn record(&self, event: AuditEvent) {
        eprintln!("audit: {event}");
    }
}

/// Records every event on each of its sinks, in order.
#[derive(Debug, Default)]
pub struct FanoutAuditSink(pub Vec<std::sync::Arc<dyn AuditSink>>);

impl AuditSink for FanoutAuditSink {
    fn record(&self, event: AuditEvent) {
        for sink in &self.0 {
            sink.record(event.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_escapes_free_text() {
        let event = AuditEvent::new(
            "auth.login",
            AuditActor::User {
                id: "1".into(),
                username: "eve\nforged".into(),
            },
        )
        .summary("a\r\nb");
        let line = event.to_string();
        assert!(!line.contains('\n') && !line.contains('\r'), "{line}");
        assert!(line.contains("actor_type=user"));
    }

    #[test]
    fn local_cli_actor_kind() {
        let line = AuditEvent::new("user.enable", AuditActor::LocalCli).to_string();
        assert!(line.contains("actor_type=local-cli"), "{line}");
        assert_eq!(AuditActor::LocalCli.stored_type(), "system");
    }

    #[test]
    fn refusals_and_account_changes_are_security_events() {
        let who = || AuditActor::Anonymous;
        assert!(AuditEvent::new("role.create", who()).is_security());
        assert!(
            AuditEvent::new("server.start", who())
                .outcome(AuditOutcome::Denied)
                .is_security()
        );
        assert!(!AuditEvent::new("server.start", who()).is_security());
    }
}
