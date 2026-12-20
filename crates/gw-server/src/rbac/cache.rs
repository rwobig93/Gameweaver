//! Cross-request cache of effective grants.
//!
//! Grants are resolved from the database once per request and the result is kept for at
//! most [`MAX_TTL`], so a change made outside this process (another server instance, a
//! restore) takes effect within that time. Changes made through this process call
//! [`invalidate`], which takes effect at once. The event bus calls the same hook for changes
//! announced by other components. Every invalidation is also published on a change feed
//! ([`GrantCache::subscribe`]), so long-lived connections re-check their access at once
//! instead of waiting for their next periodic check.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gw_db::{Db, DbError};
use tokio::sync::broadcast;

use super::principal::EffectiveGrants;

/// Longest time a cached entry is used.
pub const MAX_TTL: Duration = Duration::from_secs(30);
/// Entries kept before the cache starts over; bounds memory on large installations.
const MAX_ENTRIES: usize = 10_000;
/// Invalidations the change feed buffers for a slow subscriber.
const FEED_CAPACITY: usize = 256;

/// What to drop from the cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invalidation {
    /// One account's grants changed.
    User(String),
    /// A role, or a grant held by a role, changed; any account may be affected.
    All,
    /// A server was removed with its grants; any account may lose access to it, nothing else
    /// changes.
    Server(String),
}

/// Effective grants by account id, with a bounded lifetime.
#[derive(Debug)]
pub struct GrantCache {
    ttl: Duration,
    entries: Mutex<HashMap<String, (Instant, Arc<EffectiveGrants>)>>,
    generation: AtomicU64,
    changes: broadcast::Sender<Invalidation>,
}

impl Default for GrantCache {
    fn default() -> Self {
        Self::new(MAX_TTL)
    }
}

impl GrantCache {
    /// A cache keeping entries for `ttl`, capped at [`MAX_TTL`].
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl: ttl.min(MAX_TTL),
            entries: Mutex::new(HashMap::new()),
            generation: AtomicU64::new(0),
            changes: broadcast::channel(FEED_CAPACITY).0,
        }
    }

    /// Receive every invalidation from now on. A receiver that lags must treat it as
    /// [`Invalidation::All`].
    pub fn subscribe(&self) -> broadcast::Receiver<Invalidation> {
        self.changes.subscribe()
    }

    fn entries(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<String, (Instant, Arc<EffectiveGrants>)>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The cached grants of `user_id`, loading them when absent or expired.
    pub async fn get_or_load(
        &self,
        db: &Db,
        user_id: &str,
    ) -> Result<Arc<EffectiveGrants>, DbError> {
        if let Some((at, grants)) = self.entries().get(user_id)
            && at.elapsed() < self.ttl
        {
            return Ok(Arc::clone(grants));
        }
        // A load that overlaps an invalidation is used for this request but not cached, so
        // it cannot bring back grants that were just revoked.
        let generation = self.generation.load(Ordering::Acquire);
        let grants = Arc::new(EffectiveGrants::load(db, user_id).await?);
        let mut entries = self.entries();
        if self.generation.load(Ordering::Acquire) == generation && !self.ttl.is_zero() {
            if entries.len() >= MAX_ENTRIES {
                entries.clear();
            }
            entries.insert(user_id.to_owned(), (Instant::now(), Arc::clone(&grants)));
        }
        Ok(grants)
    }

    /// Drop cached entries; see [`invalidate`].
    pub fn invalidate(&self, what: &Invalidation) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        {
            let mut entries = self.entries();
            match what {
                Invalidation::User(id) => {
                    entries.remove(id);
                }
                Invalidation::All | Invalidation::Server(_) => entries.clear(),
            }
        }
        // Announced after the entries are gone, so a subscriber that re-checks on receipt
        // loads fresh grants. Having no subscribers is not an error.
        let _ = self.changes.send(what.clone());
    }
}

/// Hook called whenever roles or grants change, by this module's writers and by the event
/// bus for changes announced by other components.
pub fn invalidate(cache: &GrantCache, what: &Invalidation) {
    cache.invalidate(what);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ttl_is_capped() {
        assert_eq!(GrantCache::new(Duration::from_secs(600)).ttl, MAX_TTL);
        assert_eq!(
            GrantCache::new(Duration::from_secs(5)).ttl,
            Duration::from_secs(5)
        );
    }

    #[test]
    fn invalidation_drops_entries_and_bumps_the_generation() {
        let cache = GrantCache::default();
        let grants = Arc::new(EffectiveGrants::none());
        cache
            .entries()
            .insert("a".into(), (Instant::now(), Arc::clone(&grants)));
        cache
            .entries()
            .insert("b".into(), (Instant::now(), Arc::clone(&grants)));
        invalidate(&cache, &Invalidation::User("a".into()));
        assert!(!cache.entries().contains_key("a"));
        assert!(cache.entries().contains_key("b"));
        invalidate(&cache, &Invalidation::All);
        assert!(cache.entries().is_empty());
        assert_eq!(cache.generation.load(Ordering::Acquire), 2);
    }

    #[test]
    fn every_invalidation_is_published_after_the_entries_are_gone() {
        let cache = GrantCache::default();
        let mut feed = cache.subscribe();
        cache.entries().insert(
            "a".into(),
            (Instant::now(), Arc::new(EffectiveGrants::none())),
        );
        invalidate(&cache, &Invalidation::User("a".into()));
        assert_eq!(feed.try_recv().unwrap(), Invalidation::User("a".into()));
        assert!(!cache.entries().contains_key("a"));
        invalidate(&cache, &Invalidation::All);
        assert_eq!(feed.try_recv().unwrap(), Invalidation::All);
        // With no subscriber nothing fails.
        drop(feed);
        invalidate(&cache, &Invalidation::All);
    }
}
