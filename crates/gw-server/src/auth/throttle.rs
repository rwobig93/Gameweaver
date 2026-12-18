//! In-memory attempt limits for sign-in, setup, reset, second-factor and token routes.
//!
//! Each key has a token bucket. An attempt on an empty bucket blocks the key for a backoff
//! that doubles with every further violation up to a cap; the backoff resets once the bucket
//! has refilled. There is no permanent lockout, so a target account recovers on its own.
//! IPv6 clients are keyed by their /64 so rotating addresses within one allocation does not
//! reset the limit.
//!
//! Account limits are reserved with [`Throttle::reserve_account`] before the credential is
//! checked: the reservation takes a token under the same lock as the check, so concurrent
//! attempts from many addresses cannot all pass before the first failure is recorded.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Keys kept before idle entries are pruned.
const MAX_KEYS: usize = 50_000;

/// Route group a limit applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
    /// `POST /auth/login`.
    Login,
    /// `POST /setup`.
    Setup,
    /// Password reset issue and redemption, email confirmation and invitation acceptance.
    Reset,
    /// Requests that make the server send an account email to an address.
    Mail,
    /// Current-password checks on authenticated routes.
    PasswordChange,
    /// API token creation and use.
    Token,
    /// Second-factor codes: sign-in, step-up, enrollment and turning MFA off.
    Mfa,
}

/// Bucket size and refill rate of one kind of key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit {
    /// Attempts allowed in a burst.
    pub burst: u32,
    /// Time to regain one attempt.
    pub refill: Duration,
    /// Longest backoff.
    pub max_backoff: Duration,
}

impl Limit {
    /// Per client address: 5 rapid attempts, then one every 12 seconds.
    pub const PER_IP: Self = Self {
        burst: 5,
        refill: Duration::from_secs(12),
        max_backoff: Duration::from_mins(15),
    };
    /// Per account, counting attempts in flight and failures: 10 failures, then one every
    /// minute. A success clears the account.
    pub const PER_ACCOUNT: Self = Self {
        burst: 10,
        refill: Duration::from_secs(60),
        max_backoff: Duration::from_mins(15),
    };
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Subject {
    Ip(IpAddr),
    Account(String),
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: f64,
    updated: Instant,
    strikes: u32,
    blocked_until: Option<Instant>,
}

impl Bucket {
    fn full(limit: Limit, now: Instant) -> Self {
        Self {
            tokens: f64::from(limit.burst),
            updated: now,
            strikes: 0,
            blocked_until: None,
        }
    }

    fn refill(&mut self, limit: Limit, now: Instant) {
        let elapsed = now.saturating_duration_since(self.updated).as_secs_f64();
        let gained = elapsed / limit.refill.as_secs_f64().max(f64::EPSILON);
        self.tokens = (self.tokens + gained).min(f64::from(limit.burst));
        self.updated = now;
        if self.tokens >= f64::from(limit.burst) {
            self.strikes = 0;
        }
    }

    fn blocked(&self, now: Instant) -> Option<Duration> {
        self.blocked_until
            .filter(|until| *until > now)
            .map(|until| until - now)
    }

    /// Take one token, or start or extend the backoff and return it.
    fn take(&mut self, limit: Limit, now: Instant) -> Result<(), Duration> {
        if let Some(wait) = self.blocked(now) {
            return Err(wait);
        }
        self.refill(limit, now);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            return Ok(());
        }
        Err(self.penalise(limit, now))
    }

    /// Start or extend the backoff after an attempt on an empty bucket and return it.
    fn penalise(&mut self, limit: Limit, now: Instant) -> Duration {
        self.strikes = self.strikes.saturating_add(1);
        let factor = 1_u32.checked_shl(self.strikes - 1).unwrap_or(u32::MAX);
        let backoff = limit
            .refill
            .checked_mul(factor)
            .unwrap_or(limit.max_backoff)
            .min(limit.max_backoff);
        self.blocked_until = Some(now + backoff);
        backoff
    }

    /// Return a reserved token that was never spent on a credential check.
    fn refund(&mut self, limit: Limit) {
        self.tokens = (self.tokens + 1.0).min(f64::from(limit.burst));
    }

    fn idle(&self, limit: Limit, now: Instant) -> bool {
        let mut copy = *self;
        copy.refill(limit, now);
        copy.blocked(now).is_none() && copy.tokens >= f64::from(limit.burst)
    }
}

/// Attempt limits shared by every request.
#[derive(Debug, Default)]
pub struct Throttle {
    buckets: Mutex<HashMap<(Scope, Subject), Bucket>>,
}

impl Throttle {
    /// Count one attempt from `ip`; `Err` holds the time until the next is accepted.
    pub fn hit_ip(&self, scope: Scope, ip: IpAddr) -> Result<(), Duration> {
        self.with_bucket(scope, Subject::Ip(ip_key(ip)), Limit::PER_IP, Bucket::take)
    }

    /// Whether `ip` is in a backoff, without counting an attempt. With [`Self::fail_ip`] this
    /// limits failures per address while successful attempts stay unlimited.
    pub fn check_ip(&self, scope: Scope, ip: IpAddr) -> Result<(), Duration> {
        self.check(scope, Subject::Ip(ip_key(ip)))
    }

    /// Count a failed attempt from `ip` against the per-address limit.
    pub fn fail_ip(&self, scope: Scope, ip: IpAddr) {
        let _ = self.with_bucket(scope, Subject::Ip(ip_key(ip)), Limit::PER_IP, Bucket::take);
    }

    fn check(&self, scope: Scope, subject: Subject) -> Result<(), Duration> {
        let now = Instant::now();
        match self
            .lock()
            .get(&(scope, subject))
            .and_then(|b| b.blocked(now))
        {
            Some(wait) => Err(wait),
            None => Ok(()),
        }
    }

    /// Reserve one attempt against `account` before its credential is checked; `Err` holds
    /// the time until the next is accepted. See [`Attempt`].
    pub fn reserve_account(&self, scope: Scope, account: &str) -> Result<Attempt<'_>, Duration> {
        self.reserve_accounts(scope, &[account])
    }

    /// Reserve one attempt against every key in `accounts` at once, or none of them.
    pub fn reserve_accounts(
        &self,
        scope: Scope,
        accounts: &[&str],
    ) -> Result<Attempt<'_>, Duration> {
        let limit = Limit::PER_ACCOUNT;
        let now = Instant::now();
        let keys: Vec<(Scope, Subject)> = accounts
            .iter()
            .map(|account| (scope, Subject::Account((*account).to_owned())))
            .collect();
        let mut buckets = self.lock();
        if buckets.len() >= MAX_KEYS {
            prune(&mut buckets, now);
        }
        let wait = keys
            .iter()
            .filter_map(|key| buckets.get(key).and_then(|b| b.blocked(now)))
            .max();
        if let Some(wait) = wait {
            return Err(wait);
        }
        let mut empty = Vec::new();
        for key in &keys {
            let bucket = buckets
                .entry(key.clone())
                .or_insert_with(|| Bucket::full(limit, now));
            bucket.refill(limit, now);
            if bucket.tokens < 1.0 {
                empty.push(key);
            }
        }
        if !empty.is_empty() {
            let mut backoff = limit.refill;
            for key in empty {
                if let Some(bucket) = buckets.get_mut(key) {
                    backoff = backoff.max(bucket.penalise(limit, now));
                }
            }
            return Err(backoff);
        }
        for key in &keys {
            if let Some(bucket) = buckets.get_mut(key) {
                bucket.tokens -= 1.0;
            }
        }
        Ok(Attempt {
            throttle: self,
            keys,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(Scope, Subject), Bucket>> {
        // A poisoned lock only means another request panicked mid-update; the map is still
        // usable, and refusing every sign-in would be worse.
        self.buckets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn with_bucket<T>(
        &self,
        scope: Scope,
        subject: Subject,
        limit: Limit,
        f: impl FnOnce(&mut Bucket, Limit, Instant) -> T,
    ) -> T {
        let now = Instant::now();
        let mut buckets = self.lock();
        if buckets.len() >= MAX_KEYS {
            prune(&mut buckets, now);
        }
        let bucket = buckets
            .entry((scope, subject))
            .or_insert_with(|| Bucket::full(limit, now));
        f(bucket, limit, now)
    }
}

/// One attempt reserved against account keys while their credential is checked.
///
/// It counts as a failure from the moment it is reserved, so the attempts in flight and the
/// failures together never exceed the account limit. Settle it with [`Self::succeed`],
/// [`Self::fail`] or [`Self::release`]; dropping it unsettled, for example when the request
/// is cancelled, keeps it counted as a failure.
#[derive(Debug)]
#[must_use = "settle the attempt with `succeed`, `fail` or `release`"]
pub struct Attempt<'a> {
    throttle: &'a Throttle,
    keys: Vec<(Scope, Subject)>,
}

impl Attempt<'_> {
    /// The credential was right: forget the failures of every key.
    pub fn succeed(self) {
        let mut buckets = self.throttle.lock();
        for key in &self.keys {
            buckets.remove(key);
        }
    }

    /// The credential was wrong: the attempt stays counted.
    pub fn fail(self) {}

    /// The credential was never judged, for example after a database error: give the
    /// attempt back. Never call this after a wrong credential.
    pub fn release(self) {
        let mut buckets = self.throttle.lock();
        for key in &self.keys {
            if let Some(bucket) = buckets.get_mut(key) {
                bucket.refund(Limit::PER_ACCOUNT);
            }
        }
    }
}

/// Drop entries that are back to a full bucket; if that is not enough, drop the oldest half
/// of the address keys. Account and session keys are only dropped once idle, so address
/// pressure can never reset a blocked or failing account.
fn prune(buckets: &mut HashMap<(Scope, Subject), Bucket>, now: Instant) {
    buckets.retain(|(_, subject), bucket| {
        let limit = match subject {
            Subject::Ip(_) => Limit::PER_IP,
            Subject::Account(_) => Limit::PER_ACCOUNT,
        };
        !bucket.idle(limit, now)
    });
    if buckets.len() >= MAX_KEYS {
        let mut ages: Vec<Instant> = buckets
            .iter()
            .filter(|((_, subject), _)| matches!(subject, Subject::Ip(_)))
            .map(|(_, b)| b.updated)
            .collect();
        if ages.is_empty() {
            return;
        }
        ages.sort_unstable();
        let cutoff = ages[ages.len() / 2];
        buckets.retain(|(_, subject), bucket| {
            !matches!(subject, Subject::Ip(_)) || bucket.updated > cutoff
        });
    }
}

/// IPv4 as is; IPv6 reduced to its /64.
fn ip_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let bits = u128::from(v6) & (u128::MAX << 64);
            IpAddr::V6(bits.into())
        }
        v4 @ IpAddr::V4(_) => v4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn sixth_rapid_attempt_is_refused_with_a_wait() {
        let t = Throttle::default();
        for _ in 0..5 {
            assert!(t.hit_ip(Scope::Login, ip("192.0.2.1")).is_ok());
        }
        let wait = t.hit_ip(Scope::Login, ip("192.0.2.1")).unwrap_err();
        assert!(wait > Duration::ZERO && wait <= Limit::PER_IP.max_backoff);
        // Other addresses and scopes are independent.
        assert!(t.hit_ip(Scope::Login, ip("192.0.2.2")).is_ok());
        assert!(t.hit_ip(Scope::Setup, ip("192.0.2.1")).is_ok());
    }

    #[test]
    fn backoff_doubles_and_is_capped() {
        let limit = Limit::PER_IP;
        let start = Instant::now();
        let mut b = Bucket::full(limit, start);
        b.tokens = 0.0;
        let first = b.take(limit, start).unwrap_err();
        assert_eq!(first, limit.refill);
        // Waiting out the backoff earns one token; the next violation doubles the backoff.
        let later = start + first;
        assert!(b.take(limit, later).is_ok());
        let second = b.take(limit, later).unwrap_err();
        assert_eq!(second, limit.refill * 2);
        b.strikes = 40;
        b.blocked_until = None;
        b.tokens = 0.0;
        assert_eq!(b.take(limit, later).unwrap_err(), limit.max_backoff);
    }

    #[test]
    fn account_counts_failures_and_resets_on_success() {
        let t = Throttle::default();
        for _ in 0..3 {
            t.reserve_account(Scope::Login, "alice").unwrap().succeed();
        }
        for _ in 0..Limit::PER_ACCOUNT.burst {
            t.reserve_account(Scope::Login, "alice").unwrap().fail();
        }
        let wait = t.reserve_account(Scope::Login, "alice").unwrap_err();
        assert_eq!(wait, Limit::PER_ACCOUNT.refill);
        // Other accounts and scopes are independent.
        t.reserve_account(Scope::Login, "carol").unwrap().fail();
        t.reserve_account(Scope::Mfa, "alice").unwrap().fail();
        // A success forgives the failures before it.
        for _ in 1..Limit::PER_ACCOUNT.burst {
            t.reserve_account(Scope::Login, "bob").unwrap().fail();
        }
        t.reserve_account(Scope::Login, "bob").unwrap().succeed();
        for _ in 0..Limit::PER_ACCOUNT.burst {
            t.reserve_account(Scope::Login, "bob").unwrap().fail();
        }
        assert!(t.reserve_account(Scope::Login, "bob").is_err());
    }

    #[test]
    fn attempts_in_flight_count_against_the_account() {
        let t = Throttle::default();
        let held: Vec<_> = (0..Limit::PER_ACCOUNT.burst)
            .map(|_| t.reserve_account(Scope::Mfa, "alice").unwrap())
            .collect();
        // None of the held attempts has failed yet, and still the next one is refused.
        assert!(t.reserve_account(Scope::Mfa, "alice").is_err());
        assert!(t.reserve_account(Scope::Mfa, "alice").is_err());
        drop(held);
        assert!(t.reserve_account(Scope::Mfa, "alice").is_err());
    }

    #[test]
    fn a_released_attempt_is_given_back() {
        let t = Throttle::default();
        let mut held: Vec<_> = (0..Limit::PER_ACCOUNT.burst)
            .map(|_| t.reserve_account(Scope::Login, "alice").unwrap())
            .collect();
        held.pop().unwrap().release();
        t.reserve_account(Scope::Login, "alice").unwrap().fail();
        for attempt in held {
            attempt.fail();
        }
        assert!(t.reserve_account(Scope::Login, "alice").is_err());
    }

    #[test]
    fn reserving_several_keys_is_all_or_nothing() {
        let t = Throttle::default();
        for _ in 0..Limit::PER_ACCOUNT.burst {
            t.reserve_account(Scope::Mfa, "session:1").unwrap().fail();
        }
        // The exhausted session refuses the pair without spending the account's tokens.
        for _ in 0..3 {
            assert!(
                t.reserve_accounts(Scope::Mfa, &["alice", "session:1"])
                    .is_err()
            );
        }
        for _ in 0..Limit::PER_ACCOUNT.burst {
            t.reserve_accounts(Scope::Mfa, &["alice", "session:2"])
                .unwrap()
                .fail();
        }
        assert!(t.reserve_account(Scope::Mfa, "alice").is_err());
        assert!(t.reserve_account(Scope::Mfa, "session:2").is_err());
        assert!(t.reserve_account(Scope::Mfa, "session:3").is_ok());
    }

    #[test]
    fn address_failures_block_only_their_scope() {
        let t = Throttle::default();
        let addr = ip("192.0.2.9");
        for _ in 0..Limit::PER_IP.burst {
            assert!(t.check_ip(Scope::Token, addr).is_ok());
            t.fail_ip(Scope::Token, addr);
        }
        assert!(t.check_ip(Scope::Token, addr).is_ok());
        t.fail_ip(Scope::Token, addr);
        assert!(t.check_ip(Scope::Token, addr).is_err());
        // Sign-in from the same address is a separate limit.
        assert!(t.check_ip(Scope::Login, addr).is_ok());
        assert!(t.hit_ip(Scope::Login, addr).is_ok());
    }

    #[test]
    fn ipv6_is_keyed_by_prefix() {
        assert_eq!(ip_key(ip("2001:db8::1")), ip_key(ip("2001:db8::ffff")));
        assert_ne!(ip_key(ip("2001:db8::1")), ip_key(ip("2001:db8:0:1::1")));
        assert_eq!(ip_key(ip("::ffff:192.0.2.1")), ip("192.0.2.1"));
    }

    /// One attempt from each of `count` distinct /64 prefixes.
    fn flood(t: &Throttle, count: usize) {
        for i in 0..count {
            let addr = ip(&format!("2001:db8:{:x}:{:x}::1", i >> 16, i & 0xffff));
            let _ = t.hit_ip(Scope::Login, addr);
        }
    }

    #[test]
    fn address_flood_keeps_blocked_and_failing_accounts() {
        let t = Throttle::default();
        for _ in 0..Limit::PER_ACCOUNT.burst {
            t.reserve_account(Scope::Login, "blocked").unwrap().fail();
        }
        assert!(t.reserve_account(Scope::Login, "blocked").is_err());
        for _ in 0..3 {
            t.reserve_account(Scope::Login, "failing").unwrap().fail();
        }
        let held = t.reserve_account(Scope::Mfa, "session:1").unwrap();

        flood(&t, 3 * MAX_KEYS);

        assert!(t.reserve_account(Scope::Login, "blocked").is_err());
        {
            let buckets = t.lock();
            let key = (Scope::Login, Subject::Account("failing".to_owned()));
            assert!(buckets[&key].tokens < f64::from(Limit::PER_ACCOUNT.burst) - 2.0);
            let key = (Scope::Mfa, Subject::Account("session:1".to_owned()));
            assert!(buckets.contains_key(&key));
        }
        held.fail();
    }

    #[test]
    fn memory_stays_bounded_under_address_flood() {
        let t = Throttle::default();
        t.reserve_account(Scope::Login, "alice").unwrap().fail();
        flood(&t, 4 * MAX_KEYS);
        assert!(t.lock().len() <= MAX_KEYS);
    }

    #[test]
    fn prune_keeps_active_keys() {
        let now = Instant::now();
        let mut map = HashMap::new();
        map.insert(
            (Scope::Login, Subject::Ip(ip("192.0.2.1"))),
            Bucket::full(Limit::PER_IP, now),
        );
        let mut busy = Bucket::full(Limit::PER_IP, now);
        busy.tokens = 0.0;
        map.insert((Scope::Login, Subject::Ip(ip("192.0.2.2"))), busy);
        prune(&mut map, now);
        assert_eq!(map.len(), 1);
    }
}
