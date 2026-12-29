//! Host-local IP rule recovery: `gw-server ip-rules ...`.
//!
//! These commands change the rules in the database directly, so they work while the web UI
//! refuses the operator's address. A running server applies the change within its refresh
//! interval (10 seconds); a stopped server loads it at start. Access to the host (config
//! file and database) is the trust boundary. Every change is audited with actor `local-cli`.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::bail;
use clap::Subcommand;
use gw_db::Db;
use gw_db::repo::ip_rules::{
    ACTION_ALLOW, ACTION_DENY, IpRuleRepo, IpRuleRow, SOURCE_AUTO, SOURCE_MANUAL, SqlIpRuleRepo,
};
use serde_json::json;

use crate::audit::{
    AuditActor, AuditEvent, AuditSink, DbAuditSink, FanoutAuditSink, StderrAuditSink,
};
use crate::config::ServerConfig;
use crate::http::ipfilter::{RuleSet, parse_cidr};
use crate::jobs::clock::{Clock, SystemClock, stamp};

/// Actions under `ip-rules`.
#[derive(Debug, Subcommand)]
pub enum IpRulesAction {
    /// List every rule.
    List {
        /// Config file; defaults to `GW_CONFIG` or the platform location.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Delete every rule, or only the automatic blocks.
    Clear {
        /// Delete only the automatic blocks and keep the manual rules.
        #[arg(long)]
        auto_only: bool,
        /// Config file; defaults to `GW_CONFIG` or the platform location.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Allow an address or CIDR range and lift the automatic blocks inside it.
    Allow {
        /// The address or range, such as 192.0.2.10 or 192.0.2.0/24.
        cidr: String,
        /// Why the rule exists.
        #[arg(long, default_value = "added with gw-server ip-rules allow")]
        reason: String,
        /// Config file; defaults to `GW_CONFIG` or the platform location.
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

/// Rule changes on one database.
pub struct IpRulesCli {
    db: Db,
    audit: Arc<dyn AuditSink>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for IpRulesCli {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IpRulesCli").finish_non_exhaustive()
    }
}

impl IpRulesCli {
    /// Operations on `db`, auditing to `audit`.
    pub fn new(db: Db, audit: Arc<dyn AuditSink>) -> Self {
        Self {
            db,
            audit,
            clock: Arc::new(SystemClock),
        }
    }

    fn repo(&self) -> SqlIpRuleRepo {
        SqlIpRuleRepo::new(self.db.clone())
    }

    /// Every rule, one per line.
    pub async fn list(&self) -> anyhow::Result<String> {
        let entries = self.repo().list().await?;
        if entries.is_empty() {
            return Ok("no IP rules".into());
        }
        let mut out = String::new();
        for entry in entries {
            let rule = entry.rule;
            let _ = writeln!(
                out,
                "{}  {:<6} {:<6} {:<43} expires {}  {}",
                rule.id,
                rule.action,
                rule.source,
                rule.cidr,
                rule.expires_at.as_deref().unwrap_or("never"),
                rule.reason
            );
        }
        Ok(out.trim_end().to_owned())
    }

    /// Delete every rule, or only the automatic blocks.
    pub async fn clear(&self, auto_only: bool) -> anyhow::Result<String> {
        let deleted = self.repo().delete_all(auto_only).await?;
        let what = if auto_only {
            "automatic blocks"
        } else {
            "IP rules"
        };
        self.audit.record(
            AuditEvent::new("ip_rule.clear", AuditActor::LocalCli)
                .changes(json!({ "auto_only": auto_only, "deleted": deleted }))
                .summary(format!("deleted {deleted} {what}")),
        );
        Ok(format!(
            "deleted {deleted} {what}; a running server applies this within 10 seconds"
        ))
    }

    /// Add a manual allow rule for `cidr` and delete the automatic blocks inside it. The
    /// result names manual deny rules that still refuse the range, since deny wins.
    pub async fn allow(&self, cidr: &str, reason: &str) -> anyhow::Result<String> {
        let net = parse_cidr(cidr).map_err(anyhow::Error::msg)?;
        let reason = reason.trim();
        if reason.chars().count() > 256 || reason.chars().any(char::is_control) {
            bail!("the reason must be plain text of at most 256 characters");
        }
        let repo = self.repo();
        let entries = repo.list().await?;
        let now = self.clock.now();
        let was_allowlist = RuleSet::from_rows(entries.iter().map(|e| &e.rule)).allowlist_mode(now);
        let mut out = String::new();

        let text = net.to_string();
        if entries
            .iter()
            .any(|e| e.rule.cidr == text && e.rule.action == ACTION_ALLOW)
        {
            let _ = writeln!(out, "{text} already has an allow rule");
        } else {
            let row = IpRuleRow {
                id: gw_db::new_id(),
                cidr: text.clone(),
                action: ACTION_ALLOW.to_owned(),
                source: SOURCE_MANUAL.to_owned(),
                reason: reason.to_owned(),
                expires_at: None,
                created_by: None,
                created_at: stamp(now),
                hits: 0,
            };
            let (tx_repo, insert) = (repo.clone(), row.clone());
            self.db
                .tx(move |tx| Box::pin(async move { tx_repo.insert_in(tx, &insert).await }))
                .await?;
            self.audit.record(
                AuditEvent::new("ip_rule.create", AuditActor::LocalCli)
                    .target("ip_rule", &row.id)
                    .changes(
                        json!({ "cidr": row.cidr, "action": row.action, "reason": row.reason }),
                    )
                    .summary(format!("added the {} rule for {}", row.action, row.cidr)),
            );
            let _ = writeln!(out, "added an allow rule for {text}");
        }

        let mut lifted = 0;
        for entry in &entries {
            let rule = &entry.rule;
            let Ok(rule_net) = parse_cidr(&rule.cidr) else {
                continue;
            };
            if rule.action != ACTION_DENY {
                continue;
            }
            if rule.source == SOURCE_AUTO && net.covers(&rule_net) {
                let (tx_repo, id) = (repo.clone(), rule.id.clone());
                let deleted = self
                    .db
                    .tx(move |tx| Box::pin(async move { tx_repo.delete_in(tx, &id).await }))
                    .await?;
                if deleted {
                    lifted += 1;
                    self.audit.record(
                        AuditEvent::new("ip_rule.delete", AuditActor::LocalCli)
                            .target("ip_rule", &rule.id)
                            .changes(json!({ "cidr": rule.cidr, "action": rule.action, "source": rule.source }))
                            .summary(format!("removed the {} rule for {}", rule.action, rule.cidr)),
                    );
                }
            } else if rule.source == SOURCE_MANUAL && net.overlaps(&rule_net) {
                let _ = writeln!(
                    out,
                    "warning: the manual deny rule {} ({}) still refuses addresses in {text}; deny wins over allow. Remove it in the web UI or run `gw-server ip-rules clear`",
                    rule.id, rule.cidr
                );
            }
        }
        if lifted > 0 {
            let _ = writeln!(out, "lifted {lifted} automatic blocks inside {text}");
        }
        if !was_allowlist {
            let _ = writeln!(
                out,
                "warning: allowlist mode is now on: only addresses with an allow rule, and local clients, can reach the web UI and API"
            );
        }
        let _ = write!(out, "a running server applies this within 10 seconds");
        Ok(out)
    }
}

/// Run `action`: load the config, open the database, act and print the result.
pub async fn run(action: IpRulesAction) -> anyhow::Result<()> {
    let config_path = match &action {
        IpRulesAction::List { config }
        | IpRulesAction::Clear { config, .. }
        | IpRulesAction::Allow { config, .. } => config.clone(),
    };
    let path = crate::cli::resolve_config_path(config_path);
    let config = ServerConfig::load(path.as_deref())?;
    let db = crate::database::open(&config)
        .await
        .map_err(|e| anyhow::anyhow!("cannot open the database: {e}"))?;
    // The CLI runs in its own process, so its events are stored directly and flushed below.
    let store = DbAuditSink::spawn(db.clone());
    let audit = Arc::new(FanoutAuditSink(vec![
        Arc::new(StderrAuditSink),
        store.clone(),
    ]));
    let cli = IpRulesCli::new(db.clone(), audit);
    let result = match action {
        IpRulesAction::List { .. } => cli.list().await,
        IpRulesAction::Clear { auto_only, .. } => cli.clear(auto_only).await,
        IpRulesAction::Allow { cidr, reason, .. } => cli.allow(&cidr, &reason).await,
    };
    store.shutdown().await;
    db.close().await;
    println!("{}", result?);
    Ok(())
}
