//! IP allow and deny rules of the browser and API listener.
//!
//! [`enforce`] runs on every request of the browser listener before CSRF checks, routing and
//! authentication. The Woven listener has its own router and mutual TLS and no IP rules.
//! The client address comes from [`crate::client_ip`], so forwarding headers count only from
//! `http.trusted_proxies`.
//!
//! A request is decided in this order:
//!
//! 1. A local client always passes: its resolved address is loopback and it carried no
//!    `X-Forwarded-For` or `Forwarded` header. A same-host proxy that is not a trusted proxy
//!    forwards remote clients from loopback with such a header, so they are not local.
//! 2. A live deny rule (manual or automatic) that covers the address refuses it.
//! 3. When any live allow rule exists (allowlist mode), only covered addresses pass.
//! 4. Anything else passes.
//!
//! Refusals are a 403 with the generic `forbidden` body. Rules live in memory: they are
//! reloaded after every change made through the API and every refresh interval, which also
//! picks up changes made by `gw-server ip-rules` while the server runs. Hit counters are
//! flushed on the same interval.
//!
//! Automatic blocks: more than `security.autoblock.threshold` failed sign-ins or
//! registrations from one address (IPv6: one /64) within the window add a temporary deny.
//! A repeat within a day of the previous block ending doubles the block, up to the maximum.
//! Addresses covered by a manual allow rule and local clients are never blocked
//! automatically.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::Duration;

use axum::extract::{ConnectInfo, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use gw_db::repo::ip_rules::{
    ACTION_ALLOW, ACTION_DENY, IpRuleRepo, IpRuleRow, SOURCE_AUTO, SqlIpRuleRepo,
};
use gw_db::{Db, DbError};
use jiff::{SignedDuration, Timestamp};
use serde_json::json;
use tokio::task::JoinHandle;

use crate::app::AppState;
use crate::audit::{AuditActor, AuditEvent};
use crate::client_ip::{ClientIp, IpNet};
use crate::error::ApiError;
use crate::jobs::clock::{Clock, SystemClock, stamp};
use crate::settings::{SettingDef, SettingKind, Settings, SettingsRegistry};

/// Setting: apply the IP rules. Forcing it off through the environment is the recovery path
/// when the CLI cannot be used.
pub const ENABLED: &str = "security.ip_rules.enabled";
/// Setting: add temporary denies after repeated failures.
pub const AUTOBLOCK_ENABLED: &str = "security.autoblock.enabled";
/// Setting: failures from one address tolerated within the window.
pub const AUTOBLOCK_THRESHOLD: &str = "security.autoblock.threshold";
/// Setting: the window failures are counted in.
pub const AUTOBLOCK_WINDOW: &str = "security.autoblock.window_secs";
/// Setting: the length of a first block.
pub const AUTOBLOCK_BLOCK: &str = "security.autoblock.block_secs";
/// Setting: the longest block a repeat offender gets.
pub const AUTOBLOCK_MAX_BLOCK: &str = "security.autoblock.max_block_secs";

/// Most manual rules.
pub const MAX_MANUAL_RULES: i64 = 1_000;
/// Most live automatic rules; past this, new automatic blocks are skipped with a warning.
pub const MAX_AUTO_RULES: usize = 10_000;
/// How long after its end an automatic block still counts for a repeat.
pub const REPEAT_MEMORY: Duration = Duration::from_hours(24);
/// Default refresh interval of the rules and hit counters.
pub const DEFAULT_REFRESH: Duration = Duration::from_secs(10);
/// Addresses with failures remembered before idle ones are pruned.
const MAX_FAILURE_KEYS: usize = 50_000;

/// Register the settings.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(SettingDef::boolean(
        ENABLED,
        true,
        "Apply the IP allow and deny rules; force off with GW_SETTING__SECURITY__IP_RULES__ENABLED=false to recover from a lockout",
    ));
    registry.add(SettingDef::boolean(
        AUTOBLOCK_ENABLED,
        true,
        "Block an address for a while after repeated failed sign-ins or registrations",
    ));
    registry.add(SettingDef::new(
        AUTOBLOCK_THRESHOLD,
        SettingKind::Int { min: 3, max: 1000 },
        json!(AutoBlock::DEFAULT.threshold),
        "Failed sign-ins or registrations from one address allowed within the window; one more blocks it",
    ));
    registry.add(SettingDef::new(
        AUTOBLOCK_WINDOW,
        SettingKind::Duration {
            min_secs: 60,
            max_secs: 86_400,
        },
        json!(AutoBlock::DEFAULT.window.as_secs()),
        "Seconds in which failures are counted",
    ));
    registry.add(SettingDef::new(
        AUTOBLOCK_BLOCK,
        SettingKind::Duration {
            min_secs: 60,
            max_secs: 604_800,
        },
        json!(AutoBlock::DEFAULT.block.as_secs()),
        "Seconds a first automatic block lasts; each repeat within a day doubles it",
    ));
    registry.add(SettingDef::new(
        AUTOBLOCK_MAX_BLOCK,
        SettingKind::Duration {
            min_secs: 60,
            max_secs: 2_592_000,
        },
        json!(AutoBlock::DEFAULT.max_block.as_secs()),
        "Longest automatic block in seconds",
    ));
}

/// Whether the rules apply. Unreadable settings count as on.
pub fn enabled(settings: Option<&Settings>) -> bool {
    settings.is_none_or(|s| s.get::<bool>(ENABLED).unwrap_or(true))
}

/// The automatic block settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoBlock {
    /// Whether failures add blocks.
    pub enabled: bool,
    /// Failures allowed within the window.
    pub threshold: u32,
    /// The counting window.
    pub window: Duration,
    /// A first block.
    pub block: Duration,
    /// The longest block.
    pub max_block: Duration,
}

impl AutoBlock {
    /// 20 failures in 10 minutes, then a 1 hour block doubling up to 24 hours.
    pub const DEFAULT: Self = Self {
        enabled: true,
        threshold: 20,
        window: Duration::from_mins(10),
        block: Duration::from_hours(1),
        max_block: Duration::from_hours(24),
    };

    /// The settings, with defaults for anything missing.
    pub fn from_settings(settings: Option<&Settings>) -> Self {
        let d = Self::DEFAULT;
        let Some(s) = settings else {
            return d;
        };
        Self {
            enabled: s.get(AUTOBLOCK_ENABLED).unwrap_or(d.enabled),
            threshold: s
                .get::<u64>(AUTOBLOCK_THRESHOLD)
                .ok()
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(d.threshold),
            window: s.get(AUTOBLOCK_WINDOW).unwrap_or(d.window),
            block: s.get(AUTOBLOCK_BLOCK).unwrap_or(d.block),
            max_block: s.get(AUTOBLOCK_MAX_BLOCK).unwrap_or(d.max_block),
        }
    }

    /// The length of the next block of an address whose previous automatic rule is
    /// `previous`: doubled when that block ended less than [`REPEAT_MEMORY`] ago.
    pub fn next_block(&self, previous: Option<&IpRuleRow>, now: Timestamp) -> Duration {
        let base = self.block.min(self.max_block);
        let Some(previous) = previous.filter(|p| p.source == SOURCE_AUTO) else {
            return base;
        };
        let (Some(created), Some(expires)) = (
            parse_time(&previous.created_at),
            previous.expires_at.as_deref().and_then(parse_time),
        ) else {
            return base;
        };
        let recent = now
            .checked_sub(signed(REPEAT_MEMORY))
            .is_ok_and(|memory| expires > memory);
        if !recent {
            return base;
        }
        let last = crate::jobs::clock::until(created, expires);
        last.saturating_mul(2).max(base).min(self.max_block)
    }
}

fn signed(d: Duration) -> SignedDuration {
    SignedDuration::try_from(d).unwrap_or(SignedDuration::MAX)
}

fn parse_time(text: &str) -> Option<Timestamp> {
    text.parse().ok()
}

/// What a rule does to the addresses it covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleAction {
    /// Let them in; any allow rule turns on allowlist mode.
    Allow,
    /// Refuse them.
    Deny,
}

impl RuleAction {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => ACTION_ALLOW,
            Self::Deny => ACTION_DENY,
        }
    }

    /// The action with the stored name `text`.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            ACTION_ALLOW => Some(Self::Allow),
            ACTION_DENY => Some(Self::Deny),
            _ => None,
        }
    }
}

/// Validate and normalize a rule's address or range: an IPv4 or IPv6 address, optionally
/// with a prefix length. Host bits are cleared and IPv4-mapped IPv6 becomes IPv4.
pub fn parse_cidr(text: &str) -> Result<IpNet, String> {
    let text = text.trim();
    if text.is_empty() || text.len() > 64 {
        return Err("enter an IP address or a CIDR range such as 192.0.2.0/24".into());
    }
    text.parse::<IpNet>().map(IpNet::normalized)
}

/// The range an automatic block covers: the address, or its /64 for IPv6.
pub fn auto_net(ip: IpAddr) -> IpNet {
    let ip = ip.to_canonical();
    match ip {
        IpAddr::V6(_) => IpNet::with_prefix(ip, 64).unwrap_or_else(|| IpNet::host(ip)),
        IpAddr::V4(_) => IpNet::host(ip),
    }
}

/// Whether the client is local: its resolved address is loopback and it sent no forwarding
/// header. Local clients are never refused, which keeps the host itself a recovery path.
pub fn is_local(client: &ClientIp) -> bool {
    client.addr.to_canonical().is_loopback() && !client.forwarded_header_present
}

/// The outcome for one client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// No rule applies.
    Pass,
    /// A local client; rules do not apply.
    Local,
    /// The allow rule with this id covers the client.
    Allowed(String),
    /// The deny rule with this id covers the client.
    Denied(String),
    /// Allowlist mode and no allow rule covers the client.
    NotAllowed,
}

impl Verdict {
    /// Whether the request is refused.
    pub fn blocks(&self) -> bool {
        matches!(self, Self::Denied(_) | Self::NotAllowed)
    }

    fn rule(&self) -> Option<&str> {
        match self {
            Self::Allowed(id) | Self::Denied(id) => Some(id),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct ActiveRule {
    id: String,
    net: IpNet,
    expires_at: Option<Timestamp>,
}

impl ActiveRule {
    fn live(&self, now: Timestamp) -> bool {
        self.expires_at.is_none_or(|at| at > now)
    }
}

/// The rules in effect, built from stored rows.
#[derive(Debug, Clone, Default)]
pub struct RuleSet {
    allow: Vec<ActiveRule>,
    deny: Vec<ActiveRule>,
    /// Automatic blocks by the network address of their [`auto_net`] range.
    auto: HashMap<IpAddr, ActiveRule>,
}

impl RuleSet {
    /// Build the set from stored rows. A row with an unreadable range is skipped; a deny row
    /// with an unreadable expiry is kept without one, an allow row is skipped.
    pub fn from_rows<'a>(rows: impl IntoIterator<Item = &'a IpRuleRow>) -> Self {
        let mut set = Self::default();
        for row in rows {
            let Ok(net) = parse_cidr(&row.cidr) else {
                tracing::warn!(id = %row.id, "skipping an IP rule with an unreadable range");
                continue;
            };
            let expires_at = match row.expires_at.as_deref().map(parse_time) {
                None => None,
                Some(Some(at)) => Some(at),
                Some(None) if row.action == ACTION_DENY => {
                    tracing::warn!(id = %row.id, "an IP deny rule has an unreadable expiry; keeping it without one");
                    None
                }
                Some(None) => {
                    tracing::warn!(id = %row.id, "skipping an IP allow rule with an unreadable expiry");
                    continue;
                }
            };
            let rule = ActiveRule {
                id: row.id.clone(),
                net,
                expires_at,
            };
            match RuleAction::parse(&row.action) {
                Some(RuleAction::Allow) => set.allow.push(rule),
                Some(RuleAction::Deny)
                    if row.source == SOURCE_AUTO && auto_net(net.addr()) == net =>
                {
                    set.auto.insert(net.addr(), rule);
                }
                Some(RuleAction::Deny) => set.deny.push(rule),
                None => {
                    tracing::warn!(id = %row.id, "skipping an IP rule with an unknown action");
                }
            }
        }
        set
    }

    /// Whether there are no rules at all, live or expired.
    pub fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.deny.is_empty() && self.auto.is_empty()
    }

    /// Whether a live allow rule exists at `now`.
    pub fn allowlist_mode(&self, now: Timestamp) -> bool {
        self.allow.iter().any(|r| r.live(now))
    }

    /// How many automatic blocks are live at `now`.
    pub fn live_auto(&self, now: Timestamp) -> usize {
        self.auto.values().filter(|r| r.live(now)).count()
    }

    /// Whether a live allow rule covers `ip`.
    pub fn allows(&self, ip: IpAddr, now: Timestamp) -> bool {
        let ip = ip.to_canonical();
        self.allow.iter().any(|r| r.live(now) && r.net.contains(ip))
    }

    /// Decide `client` at `now`.
    pub fn verdict(&self, client: &ClientIp, now: Timestamp) -> Verdict {
        if is_local(client) {
            return Verdict::Local;
        }
        let ip = client.addr.to_canonical();
        let denied = self
            .deny
            .iter()
            .find(|r| r.live(now) && r.net.contains(ip))
            .or_else(|| self.auto.get(&auto_net(ip).addr()).filter(|r| r.live(now)));
        if let Some(rule) = denied {
            return Verdict::Denied(rule.id.clone());
        }
        let mut allowlist = false;
        for rule in self.allow.iter().filter(|r| r.live(now)) {
            if rule.net.contains(ip) {
                return Verdict::Allowed(rule.id.clone());
            }
            allowlist = true;
        }
        if allowlist {
            Verdict::NotAllowed
        } else {
            Verdict::Pass
        }
    }
}

/// Failures per address within the window, bounded in keys and entries.
#[derive(Debug, Default)]
struct FailureLog {
    by_key: HashMap<IpAddr, VecDeque<Timestamp>>,
}

impl FailureLog {
    /// Record a failure of `key` at `now` and return how many fall inside `window`. At most
    /// `keep` entries are kept per key.
    fn record(&mut self, key: IpAddr, now: Timestamp, window: Duration, keep: usize) -> usize {
        let start = now.checked_sub(signed(window)).unwrap_or(Timestamp::MIN);
        if self.by_key.len() >= MAX_FAILURE_KEYS && !self.by_key.contains_key(&key) {
            self.by_key
                .retain(|_, q| q.back().is_some_and(|last| *last > start));
            if self.by_key.len() >= MAX_FAILURE_KEYS {
                // A flood of distinct addresses: forget the quietest half.
                let mut lasts: Vec<Timestamp> = self
                    .by_key
                    .values()
                    .filter_map(|q| q.back().copied())
                    .collect();
                lasts.sort_unstable();
                let cutoff = lasts[lasts.len() / 2];
                self.by_key
                    .retain(|_, q| q.back().is_some_and(|last| *last > cutoff));
            }
        }
        let queue = self.by_key.entry(key).or_default();
        queue.push_back(now);
        while queue.front().is_some_and(|at| *at <= start) || queue.len() > keep {
            queue.pop_front();
        }
        queue.len()
    }

    fn forget(&mut self, key: IpAddr) {
        self.by_key.remove(&key);
    }
}

/// Requests from local clients that the rules did not apply to, counted per minute over the
/// last hour. Behind a same-host proxy that sends no forwarding header every visitor is local.
#[derive(Debug, Default)]
struct LocalBypass {
    minutes: VecDeque<(i64, u64)>,
}

impl LocalBypass {
    const WINDOW_MINUTES: i64 = 60;

    fn record(&mut self, now: Timestamp) {
        let minute = now.as_second().div_euclid(60);
        self.expire(minute);
        match self.minutes.back_mut() {
            Some((last, count)) if *last == minute => *count += 1,
            _ => self.minutes.push_back((minute, 1)),
        }
    }

    fn expire(&mut self, minute: i64) {
        while self
            .minutes
            .front()
            .is_some_and(|(at, _)| *at <= minute - Self::WINDOW_MINUTES)
        {
            self.minutes.pop_front();
        }
    }

    fn total(&mut self, now: Timestamp) -> u64 {
        self.expire(now.as_second().div_euclid(60));
        self.minutes.iter().map(|(_, count)| count).sum()
    }
}

/// The in-memory rules, hit counters and failure counts shared by every request.
pub struct IpFilter {
    rules: RwLock<Arc<RuleSet>>,
    hits: Mutex<HashMap<String, i64>>,
    failures: Mutex<FailureLog>,
    local_bypass: Mutex<LocalBypass>,
    clock: Arc<dyn Clock>,
    refresh: Duration,
}

impl std::fmt::Debug for IpFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IpFilter")
            .field("refresh", &self.refresh)
            .finish_non_exhaustive()
    }
}

impl Default for IpFilter {
    fn default() -> Self {
        Self::new()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl IpFilter {
    /// An empty filter on the system clock.
    pub fn new() -> Self {
        Self {
            rules: RwLock::new(Arc::new(RuleSet::default())),
            hits: Mutex::new(HashMap::new()),
            failures: Mutex::new(FailureLog::default()),
            local_bypass: Mutex::new(LocalBypass::default()),
            clock: Arc::new(SystemClock),
            refresh: DEFAULT_REFRESH,
        }
    }

    /// Use `clock` for expiry and failure windows.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Reload, purge and flush every `every` instead of [`DEFAULT_REFRESH`].
    #[must_use]
    pub fn with_refresh(mut self, every: Duration) -> Self {
        self.refresh = every;
        self
    }

    /// The current time of the filter's clock.
    pub fn now(&self) -> Timestamp {
        self.clock.now()
    }

    /// The rules in effect.
    pub fn rules(&self) -> Arc<RuleSet> {
        Arc::clone(&self.rules.read().unwrap_or_else(PoisonError::into_inner))
    }

    fn install(&self, set: RuleSet) {
        *self.rules.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(set);
    }

    /// Load the stored rules.
    pub async fn reload(&self, db: &Db) -> Result<(), DbError> {
        let rows = SqlIpRuleRepo::new(db.clone()).list().await?;
        self.install(RuleSet::from_rows(rows.iter().map(|e| &e.rule)));
        Ok(())
    }

    /// Decide `client` against the rules in effect and count the hit of the deciding rule.
    pub fn check(&self, client: &ClientIp) -> Verdict {
        let now = self.now();
        let verdict = self.rules().verdict(client, now);
        if let Some(id) = verdict.rule() {
            *lock(&self.hits).entry(id.to_owned()).or_insert(0) += 1;
        } else if verdict == Verdict::Local {
            lock(&self.local_bypass).record(now);
        }
        verdict
    }

    /// Requests from local clients in the last hour that went unchecked while rules were in
    /// effect.
    pub fn local_bypassed(&self) -> u64 {
        lock(&self.local_bypass).total(self.now())
    }

    /// Write the counted hits to the database. Counts are dropped when the write fails; they
    /// are informational.
    pub async fn flush_hits(&self, db: &Db) {
        let pending: Vec<(String, i64)> = lock(&self.hits).drain().collect();
        if let Err(error) = SqlIpRuleRepo::new(db.clone()).add_hits(&pending).await {
            tracing::warn!(%error, "cannot store IP rule hit counts");
        }
    }

    /// One refresh: flush hits, delete expired rules and reload. A failed reload keeps the
    /// rules in effect.
    pub async fn tick(&self, db: &Db) {
        self.flush_hits(db).await;
        let now = self.now();
        let auto_before = now.checked_sub(signed(REPEAT_MEMORY)).unwrap_or(now);
        let repo = SqlIpRuleRepo::new(db.clone());
        if let Err(error) = repo.purge_expired(&stamp(now), &stamp(auto_before)).await {
            tracing::warn!(%error, "cannot delete expired IP rules");
        }
        if let Err(error) = self.reload(db).await {
            tracing::warn!(%error, "cannot reload the IP rules; keeping the rules in effect");
        }
    }

    /// Count a failed sign-in or registration from `client` and block its address once it
    /// passes the threshold. Never fails the calling request.
    pub async fn record_failure(&self, state: &AppState, client: &ClientIp) {
        let settings = state.settings.as_deref();
        let config = AutoBlock::from_settings(settings);
        if is_local(client) || !config.enabled || !enabled(settings) {
            return;
        }
        let ip = client.addr.to_canonical();
        let net = auto_net(ip);
        let now = self.now();
        let keep = usize::try_from(config.threshold)
            .unwrap_or(usize::MAX)
            .saturating_add(1);
        let count = {
            let mut failures = lock(&self.failures);
            let count = failures.record(net.addr(), now, config.window, keep);
            if count <= keep.saturating_sub(1) {
                return;
            }
            failures.forget(net.addr());
            count
        };
        let rules = self.rules();
        if rules.allows(ip, now) || rules.verdict(client, now).blocks() {
            return;
        }
        if rules.live_auto(now) >= MAX_AUTO_RULES {
            tracing::warn!(
                limit = MAX_AUTO_RULES,
                "too many automatic IP blocks; not blocking another address"
            );
            return;
        }
        let Some(db) = state.db.as_ref() else {
            return;
        };
        if let Err(error) = self
            .auto_block(state, db, net, ip, count, now, &config)
            .await
        {
            tracing::warn!(%error, "cannot store an automatic IP block");
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn auto_block(
        &self,
        state: &AppState,
        db: &Db,
        net: IpNet,
        ip: IpAddr,
        count: usize,
        now: Timestamp,
        config: &AutoBlock,
    ) -> Result<(), DbError> {
        let repo = SqlIpRuleRepo::new(db.clone());
        let cidr = net.to_string();
        let previous = repo.find(&cidr, ACTION_DENY).await?;
        let length = config.next_block(previous.as_ref(), now);
        let expires = now.checked_add(signed(length)).unwrap_or(Timestamp::MAX);
        let row = IpRuleRow {
            id: gw_db::new_id(),
            cidr: cidr.clone(),
            action: ACTION_DENY.to_owned(),
            source: SOURCE_AUTO.to_owned(),
            reason: format!(
                "{count} failed sign-ins or registrations within {} s",
                config.window.as_secs()
            ),
            expires_at: Some(stamp(expires)),
            created_by: None,
            created_at: stamp(now),
            hits: 0,
        };
        if !repo.upsert_auto(&row).await? {
            return Ok(());
        }
        let id = previous
            .filter(|p| p.source == SOURCE_AUTO)
            .map_or(row.id, |p| p.id);
        state.auth.audit(
            AuditEvent::new(
                "ip_rule.auto_block",
                AuditActor::System {
                    name: "ip-autoblock",
                },
            )
            .target("ip_rule", id)
            .ip(ip)
            .summary(format!(
                "blocked {cidr} for {} s after {count} failed sign-ins or registrations",
                length.as_secs()
            )),
        );
        tracing::warn!(%cidr, secs = length.as_secs(), "address blocked after repeated failures");
        self.reload(db).await
    }
}

/// The 403 of a refused request. It does not say why, so it reveals nothing about the rules.
fn blocked() -> Response {
    ApiError::Forbidden("forbidden".into()).into_response()
}

/// Refuse requests the rules block. Without rules, or with `security.ip_rules.enabled` off,
/// requests pass untouched; with rules, a request without a peer address is refused.
pub async fn enforce(State(state): State<AppState>, request: Request, next: Next) -> Response {
    if state.ip_filter.rules().is_empty() || !enabled(state.settings.as_deref()) {
        return next.run(request).await;
    }
    let Some(ConnectInfo(peer)) = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .copied()
    else {
        return blocked();
    };
    let client = state.client_ip.resolve(peer, request.headers());
    if state.ip_filter.check(&client).blocks() {
        tracing::debug!(client = %client.addr, "request refused by an IP rule");
        return blocked();
    }
    next.run(request).await
}

/// Whether the rules in effect now refuse `client`; for connections that outlive the request
/// the filter admitted. Does not count hits.
pub fn refuses(state: &AppState, client: &ClientIp) -> bool {
    let rules = state.ip_filter.rules();
    !rules.is_empty()
        && enabled(state.settings.as_deref())
        && rules.verdict(client, state.ip_filter.now()).blocks()
}

/// Load the rules and refresh them, flush hit counters and delete expired rules every
/// refresh interval until shutdown; the last hit counts are flushed on the way out.
pub async fn start(state: &AppState) -> anyhow::Result<JoinHandle<()>> {
    let db = state
        .db
        .clone()
        .ok_or_else(|| anyhow::anyhow!("the database must be attached first"))?;
    state.ip_filter.reload(&db).await?;
    let filter = Arc::clone(&state.ip_filter);
    let shutdown = state.shutdown.clone();
    Ok(tokio::spawn(async move {
        let mut interval = tokio::time::interval(filter.refresh);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval.tick().await;
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = interval.tick() => filter.tick(&db).await,
            }
        }
        filter.flush_hits(&db).await;
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(addr: &str, forwarded: bool) -> ClientIp {
        let addr: IpAddr = addr.parse().unwrap();
        ClientIp {
            addr,
            peer: addr,
            forwarded_header_present: forwarded,
            proxy_misconfigured: false,
        }
    }

    fn row(id: &str, cidr: &str, action: &str, source: &str, expires: Option<&str>) -> IpRuleRow {
        IpRuleRow {
            id: id.into(),
            cidr: cidr.into(),
            action: action.into(),
            source: source.into(),
            reason: String::new(),
            expires_at: expires.map(str::to_owned),
            created_by: None,
            created_at: "2026-01-01T00:00:00.000Z".into(),
            hits: 0,
        }
    }

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    const NOW: &str = "2026-06-01T12:00:00Z";

    #[test]
    fn deny_cidr_blocks_and_others_pass() {
        let set = RuleSet::from_rows(&[row("d", "198.51.100.0/24", "deny", "manual", None)]);
        let now = at(NOW);
        assert_eq!(
            set.verdict(&client("198.51.100.7", false), now),
            Verdict::Denied("d".into())
        );
        assert_eq!(
            set.verdict(&client("::ffff:198.51.100.7", false), now),
            Verdict::Denied("d".into())
        );
        assert_eq!(set.verdict(&client("192.0.2.1", false), now), Verdict::Pass);
    }

    #[test]
    fn allowlist_blocks_others_but_not_local_clients() {
        let set = RuleSet::from_rows(&[row("a", "192.0.2.0/24", "allow", "manual", None)]);
        let now = at(NOW);
        assert_eq!(
            set.verdict(&client("192.0.2.9", false), now),
            Verdict::Allowed("a".into())
        );
        assert_eq!(
            set.verdict(&client("203.0.113.1", false), now),
            Verdict::NotAllowed
        );
        assert_eq!(
            set.verdict(&client("127.0.0.1", false), now),
            Verdict::Local
        );
        assert_eq!(set.verdict(&client("::1", false), now), Verdict::Local);
        // A forwarded request from loopback is not local.
        assert_eq!(
            set.verdict(&client("127.0.0.1", true), now),
            Verdict::NotAllowed
        );
    }

    #[test]
    fn deny_wins_over_allow_and_local_wins_over_deny() {
        let set = RuleSet::from_rows(&[
            row("a", "10.0.0.0/8", "allow", "manual", None),
            row("d", "10.6.6.6", "deny", "manual", None),
            row("all", "0.0.0.0/0", "deny", "manual", None),
        ]);
        let now = at(NOW);
        assert!(set.verdict(&client("10.6.6.6", false), now).blocks());
        assert!(set.verdict(&client("10.1.1.1", false), now).blocks());
        assert_eq!(
            set.verdict(&client("127.0.0.1", false), now),
            Verdict::Local
        );
    }

    #[test]
    fn expired_rules_do_not_apply() {
        let set = RuleSet::from_rows(&[
            row(
                "d",
                "198.51.100.1",
                "deny",
                "manual",
                Some("2026-06-01T11:00:00.000Z"),
            ),
            row(
                "a",
                "192.0.2.0/24",
                "allow",
                "manual",
                Some("2026-06-01T11:00:00.000Z"),
            ),
        ]);
        let now = at(NOW);
        assert!(!set.is_empty());
        assert!(!set.allowlist_mode(now));
        assert_eq!(
            set.verdict(&client("198.51.100.1", false), now),
            Verdict::Pass
        );
        assert_eq!(
            set.verdict(&client("203.0.113.1", false), now),
            Verdict::Pass
        );
    }

    #[test]
    fn automatic_blocks_cover_the_ipv6_slash_64() {
        let net = auto_net("2001:db8:1:2:3:4:5:6".parse().unwrap());
        assert_eq!(net.to_string(), "2001:db8:1:2::/64");
        assert_eq!(
            auto_net("::ffff:192.0.2.1".parse().unwrap()).to_string(),
            "192.0.2.1/32"
        );
        let set = RuleSet::from_rows(&[row(
            "auto",
            "2001:db8:1:2::/64",
            "deny",
            "auto",
            Some("2026-06-01T13:00:00.000Z"),
        )]);
        let now = at(NOW);
        assert!(
            set.verdict(&client("2001:db8:1:2::99", false), now)
                .blocks()
        );
        assert!(!set.verdict(&client("2001:db8:1:3::1", false), now).blocks());
        assert_eq!(set.live_auto(now), 1);
        assert_eq!(set.live_auto(at("2026-06-01T14:00:00Z")), 0);
    }

    #[test]
    fn cidr_input_is_validated_and_normalized() {
        assert_eq!(
            parse_cidr(" 192.0.2.7/24 ").unwrap().to_string(),
            "192.0.2.0/24"
        );
        assert_eq!(
            parse_cidr("::ffff:192.0.2.7").unwrap().to_string(),
            "192.0.2.7/32"
        );
        assert!(parse_cidr("").is_err());
        assert!(parse_cidr("192.0.2.0/33").is_err());
        assert!(parse_cidr("fe80::1%eth0").is_err());
        assert!(parse_cidr("example.com").is_err());
        assert!(parse_cidr(&"1".repeat(65)).is_err());
    }

    #[test]
    fn failure_log_counts_inside_the_window_only() {
        let mut log = FailureLog::default();
        let key: IpAddr = "192.0.2.1".parse().unwrap();
        let window = Duration::from_mins(10);
        let start = at(NOW);
        for i in 0..20 {
            let now = start.checked_add(SignedDuration::from_secs(i)).unwrap();
            assert_eq!(
                log.record(key, now, window, 21),
                usize::try_from(i + 1).unwrap()
            );
        }
        // Eleven minutes later the earlier failures are outside the window.
        let later = start.checked_add(SignedDuration::from_mins(11)).unwrap();
        assert_eq!(log.record(key, later, window, 21), 1);
        log.forget(key);
        assert_eq!(log.record(key, later, window, 21), 1);
    }

    #[test]
    fn repeat_blocks_double_up_to_the_cap() {
        let config = AutoBlock::DEFAULT;
        let now = at(NOW);
        assert_eq!(config.next_block(None, now), Duration::from_hours(1));
        let mut previous = row(
            "p",
            "192.0.2.1/32",
            "deny",
            "auto",
            Some("2026-06-01T11:00:00.000Z"),
        );
        previous.created_at = "2026-06-01T10:00:00.000Z".into();
        assert_eq!(
            config.next_block(Some(&previous), now),
            Duration::from_hours(2)
        );
        previous.created_at = "2026-05-31T00:00:00.000Z".into();
        previous.expires_at = Some("2026-06-01T11:00:00.000Z".into());
        assert_eq!(
            config.next_block(Some(&previous), now),
            Duration::from_hours(24)
        );
        // A block that ended more than a day ago starts over.
        previous.created_at = "2026-05-30T10:00:00.000Z".into();
        previous.expires_at = Some("2026-05-30T11:00:00.000Z".into());
        assert_eq!(
            config.next_block(Some(&previous), now),
            Duration::from_hours(1)
        );
        // A manual rule is not a previous automatic block.
        previous.source = "manual".into();
        previous.expires_at = Some("2026-06-01T11:00:00.000Z".into());
        assert_eq!(
            config.next_block(Some(&previous), now),
            Duration::from_hours(1)
        );
    }
}
