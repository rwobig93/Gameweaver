//! Entity scopes that grants and checks refer to, and the lookups that tell whether an
//! entity exists.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, RwLock};

use gw_db::DbError;
use serde::Serialize;

use super::catalog::Verb;

/// Kind of entity a grant can be scoped to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ScopeKind {
    /// A Woven host; grants here also cover the servers on it.
    Host,
    /// A game server.
    Server,
    /// A game profile.
    Profile,
}

impl ScopeKind {
    /// Every kind.
    pub const ALL: &'static [Self] = &[Self::Host, Self::Server, Self::Profile];

    /// Stored and wire form.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Server => "server",
            Self::Profile => "profile",
        }
    }

    /// Parse the stored form; `None` for `global` and unknown kinds.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|k| k.as_str() == text)
    }

    /// The verb that makes an entity of this kind visible; without it the entity is hidden.
    pub const fn view_verb(self) -> Verb {
        match self {
            Self::Host => Verb::HostView,
            Self::Server => Verb::ServerView,
            Self::Profile => Verb::ProfileView,
        }
    }

    /// The verb that lets a holder manage grants on an entity of this kind.
    pub const fn permissions_verb(self) -> Verb {
        match self {
            Self::Host => Verb::HostPermissions,
            Self::Server => Verb::ServerPermissions,
            Self::Profile => Verb::ProfilePermissions,
        }
    }
}

/// One entity: the key grants are stored under.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ScopeKey {
    /// Entity kind.
    pub kind: ScopeKind,
    /// Entity id.
    pub id: String,
}

impl fmt::Display for ScopeKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.kind.as_str(), self.id)
    }
}

/// An entity a check is made against, with the host it lives on when it has one.
///
/// A grant on the host also applies to its servers, but only when the caller names the host
/// with [`Scope::on_host`]; leaving it out can only deny more, never allow more.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Scope {
    key: ScopeKey,
    host: Option<String>,
}

impl Scope {
    /// An entity of `kind`.
    pub fn new(kind: ScopeKind, id: impl Into<String>) -> Self {
        Self {
            key: ScopeKey {
                kind,
                id: id.into(),
            },
            host: None,
        }
    }

    /// A host.
    pub fn host(id: impl Into<String>) -> Self {
        Self::new(ScopeKind::Host, id)
    }

    /// A game server.
    pub fn server(id: impl Into<String>) -> Self {
        Self::new(ScopeKind::Server, id)
    }

    /// A game profile.
    pub fn profile(id: impl Into<String>) -> Self {
        Self::new(ScopeKind::Profile, id)
    }

    /// The same entity living on host `host_id`.
    #[must_use]
    pub fn on_host(mut self, host_id: impl Into<String>) -> Self {
        if self.key.kind != ScopeKind::Host {
            self.host = Some(host_id.into());
        }
        self
    }

    /// Kind of the entity.
    pub fn kind(&self) -> ScopeKind {
        self.key.kind
    }

    /// Id of the entity.
    pub fn id(&self) -> &str {
        &self.key.id
    }

    /// The storage key.
    pub fn key(&self) -> &ScopeKey {
        &self.key
    }

    /// The containing host's key, when named.
    pub fn host_key(&self) -> Option<ScopeKey> {
        self.host.as_ref().map(|id| ScopeKey {
            kind: ScopeKind::Host,
            id: id.clone(),
        })
    }
}

/// Boxed future returned by an [`EntityLookup`].
pub type LookupFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<Scope>, DbError>> + Send + 'a>>;

/// Finds entities of one kind, so grants are only made on entities that exist.
///
/// Features that own an entity register a lookup with
/// [`EntityLookups::register`]. A kind without a lookup has no entities.
pub trait EntityLookup: Send + Sync + fmt::Debug {
    /// The entity with `id` as a [`Scope`] (with its host when it has one), or `None`.
    fn find<'a>(&'a self, id: &'a str) -> LookupFuture<'a>;
}

/// Registered [`EntityLookup`]s by kind.
#[derive(Debug, Default)]
pub struct EntityLookups {
    lookups: RwLock<HashMap<ScopeKind, Arc<dyn EntityLookup>>>,
}

impl EntityLookups {
    /// Use `lookup` for entities of `kind`, replacing any earlier one.
    pub fn register(&self, kind: ScopeKind, lookup: Arc<dyn EntityLookup>) {
        let mut map = self
            .lookups
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.insert(kind, lookup);
    }

    /// The entity of `kind` with `id`; `None` when it does not exist or no lookup is
    /// registered for the kind.
    pub async fn find(&self, kind: ScopeKind, id: &str) -> Result<Option<Scope>, DbError> {
        let lookup = self
            .lookups
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&kind)
            .cloned();
        match lookup {
            Some(lookup) => Ok(lookup
                .find(id)
                .await?
                .filter(|scope| scope.kind() == kind && scope.id() == id)),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_round_trip() {
        for kind in ScopeKind::ALL {
            assert_eq!(ScopeKind::parse(kind.as_str()), Some(*kind));
        }
        assert_eq!(ScopeKind::parse("global"), None);
    }

    #[test]
    fn hosts_have_no_parent() {
        let host = Scope::host("h").on_host("other");
        assert_eq!(host.host_key(), None);
        let server = Scope::server("s").on_host("h");
        assert_eq!(server.host_key().map(|k| k.id), Some("h".to_owned()));
    }
}
