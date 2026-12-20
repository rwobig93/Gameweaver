//! Who an event about a server or host goes to.

use std::collections::BTreeSet;

use gw_db::repo::game_servers::GameServerRow;
use gw_db::repo::hosts::HostRow;
use gw_db::repo::updates::{SqlUpdateRepo, UpdateRepo};
use gw_db::repo::users::{SqlUserRepo, UserRepo};
use gw_db::repo::watches::{SqlWatchRepo, WatchKind, WatchRepo};
use gw_db::{Db, DbError};

use super::dispatch::{DispatchReport, Dispatcher};
use super::event::NotifyEvent;
use crate::rbac::Scope;
use crate::rbac::catalog::Verb;
use crate::rbac::principal::EffectiveGrants;
use crate::servers::service::scope_of;

/// The accounts that hear about one event.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Audience {
    /// Accounts that get an in-app notification and, when subscribed, an email.
    pub recipients: Vec<String>,
    /// The account that owns the entity, for its personal channels; empty when the entity has
    /// no enabled owner.
    pub owners: Vec<String>,
}

impl Audience {
    /// Announce `event` to this audience through `dispatcher`.
    pub async fn announce(&self, dispatcher: &Dispatcher, event: &NotifyEvent) -> DispatchReport {
        dispatcher
            .dispatch_owned(event, &self.recipients, &self.owners)
            .await
    }
}

/// Finds the accounts to notify.
#[derive(Debug, Clone)]
pub struct Recipients {
    db: Db,
}

impl Recipients {
    /// The resolver over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// Enabled accounts holding `settings.manage`: the administrators.
    pub async fn admins(&self) -> Result<Vec<String>, DbError> {
        let mut admins = Vec::new();
        for id in SqlUpdateRepo::new(self.db.clone())
            .enabled_user_ids()
            .await?
        {
            match EffectiveGrants::load(&self.db, &id).await {
                Ok(grants) if grants.has(Verb::SettingsManage, None) => admins.push(id),
                Ok(_) => {}
                Err(error) => tracing::warn!(%error, "cannot load the grants of an account"),
            }
        }
        Ok(admins)
    }

    async fn enabled(&self, id: &str) -> Result<bool, DbError> {
        match SqlUserRepo::new(self.db.clone()).get(id).await {
            Ok(user) => Ok(!user.disabled),
            Err(DbError::NotFound) => Ok(false),
            Err(other) => Err(other),
        }
    }

    /// The server's owner, always, and the enabled accounts watching it that still hold
    /// `server.view` on it, each once. Administrators are told only when they watch. The
    /// owner's personal channels apply too.
    pub async fn server(&self, server: &GameServerRow) -> Result<Audience, DbError> {
        self.entity(
            WatchKind::Server,
            &server.id,
            server.owner_id.as_deref(),
            Verb::ServerView,
            scope_of(server),
        )
        .await
    }

    /// The host's owner, always, and the enabled accounts watching it that can still see it,
    /// each once. Administrators are told only when they watch. The owner's personal channels
    /// apply too.
    pub async fn host(&self, host: &HostRow) -> Result<Audience, DbError> {
        self.entity(
            WatchKind::Host,
            &host.id,
            host.owner_id.as_deref(),
            Verb::HostView,
            Scope::host(host.id.clone()),
        )
        .await
    }

    async fn entity(
        &self,
        kind: WatchKind,
        id: &str,
        owner: Option<&str>,
        view: Verb,
        scope: Scope,
    ) -> Result<Audience, DbError> {
        let mut owners = Vec::new();
        let mut users = BTreeSet::new();
        if let Some(owner) = owner
            && self.enabled(owner).await?
        {
            owners.push(owner.to_owned());
            users.insert(owner.to_owned());
        }
        for watcher in SqlWatchRepo::new(self.db.clone())
            .watchers(kind, id)
            .await?
        {
            if users.contains(&watcher) || !self.enabled(&watcher).await? {
                continue;
            }
            match EffectiveGrants::load(&self.db, &watcher).await {
                Ok(grants) if grants.has(view, Some(&scope)) => {
                    users.insert(watcher);
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(%error, "cannot load the grants of an account"),
            }
        }
        Ok(Audience {
            recipients: users.into_iter().collect(),
            owners,
        })
    }
}
