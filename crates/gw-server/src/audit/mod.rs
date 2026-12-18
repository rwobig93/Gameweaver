//! Audit trail of security-relevant actions.
//!
//! Callers record through [`AuditSink`]. The sinks here write structured log lines; a durable
//! store replaces them without changing callers. Events never carry passwords, tokens or
//! hashes.

use std::fmt;
use std::net::IpAddr;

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
    /// The host-local recovery CLI (`gw-server admin ...`).
    LocalCli,
    /// An unauthenticated caller, such as a failed sign-in.
    Anonymous,
}

impl AuditActor {
    /// Stable actor type: `user`, `local-cli` or `anonymous`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::User { .. } => "user",
            Self::LocalCli => "local-cli",
            Self::Anonymous => "anonymous",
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
        if let AuditActor::User { id, username } = &self.actor {
            write!(f, " actor_id={id:?} actor={username:?}")?;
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

/// Writes events to standard error; used by the recovery CLI, which runs without the
/// server's log set-up.
#[derive(Debug, Default, Clone, Copy)]
pub struct StderrAuditSink;

impl AuditSink for StderrAuditSink {
    fn record(&self, event: AuditEvent) {
        eprintln!("audit: {event}");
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
    }
}
