//! DNS resolution that hands the connector only vetted addresses.
//!
//! The HTTP client asks [`GuardedResolver`] for the addresses of a host and connects to
//! exactly what it returns. Filtering here, at connect time, means there is no second lookup
//! an attacker could answer differently (DNS rebinding): an address that fails
//! [`super::ssrf::HostAllowlist::vet`] never reaches the connector. IP-literal URLs skip resolution and
//! are checked by [`super::ssrf::check_url`] instead.

use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

use super::ssrf::{Blocked, SharedAllowlist};

/// Boxed future of a [`Lookup`].
pub type LookupFuture = Pin<Box<dyn Future<Output = io::Result<Vec<IpAddr>>> + Send>>;

/// The name service behind [`GuardedResolver`]; tests replace it with a stub.
pub trait Lookup: Send + Sync {
    /// Every address of `host`.
    fn lookup(&self, host: &str) -> LookupFuture;
}

/// The operating system resolver.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemLookup;

impl Lookup for SystemLookup {
    fn lookup(&self, host: &str) -> LookupFuture {
        let host = host.to_owned();
        Box::pin(async move {
            let addrs = tokio::net::lookup_host((host.as_str(), 0)).await?;
            Ok(addrs.map(|a| a.ip()).collect())
        })
    }
}

/// Resolver that drops every address the allowlist does not accept and fails when none
/// remains.
#[derive(Clone)]
pub struct GuardedResolver {
    allow: SharedAllowlist,
    lookup: Arc<dyn Lookup>,
}

impl std::fmt::Debug for GuardedResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GuardedResolver").finish_non_exhaustive()
    }
}

impl GuardedResolver {
    /// Resolve through `lookup`, vetting against `allow`.
    pub fn new(allow: SharedAllowlist, lookup: Arc<dyn Lookup>) -> Self {
        Self { allow, lookup }
    }

    /// The vetted addresses of `host`.
    pub async fn vetted(
        &self,
        host: &str,
    ) -> Result<Vec<IpAddr>, Box<dyn std::error::Error + Send + Sync>> {
        let found = self.lookup.lookup(host).await?;
        let allow = self.allow.get();
        let listed = allow.host_listed(host);
        let mut refused = None;
        let mut vetted = Vec::with_capacity(found.len());
        for ip in found {
            match allow.vet(ip, listed) {
                Ok(()) => vetted.push(ip),
                Err(blocked) => refused = Some(blocked),
            }
        }
        if vetted.is_empty() {
            let reason = refused.unwrap_or_else(|| Blocked(format!("{host} has no address")));
            return Err(Box::new(reason));
        }
        Ok(vetted)
    }
}

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let this = self.clone();
        Box::pin(async move {
            let vetted = this.vetted(name.as_str()).await?;
            let addrs: Addrs = Box::new(vetted.into_iter().map(|ip| SocketAddr::new(ip, 0)));
            Ok(addrs)
        })
    }
}
