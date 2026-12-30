//! The steps of server creation that other features plug into.
//!
//! Creation runs in one transaction, in this order:
//!
//! 1. the request is validated (name, host, game, host OS, profiles);
//! 2. [`CreateGuard`]s run in ascending [`CreateGuard::order`]: read-only checks that may
//!    refuse, or answer with the 202 of an earlier identical request ([`GuardOutcome::Replay`]);
//! 3. the `game_servers` row and its override profile are inserted;
//! 4. [`CreateEffect`]s run in ascending [`CreateEffect::order`]: writes that belong to the
//!    new server;
//! 5. the `server_install` command is stored. The dispatcher sees it only after the commit,
//!    so a rolled back create never leaves a command, port, grant or debit behind.
//!
//! Any hook error rolls the whole transaction back. Hooks with the same order run in
//! registration order.
//!
//! Order values:
//!
//! | Kind | Order | Hook | Feature |
//! | --- | --- | --- | --- |
//! | guard | 100 | idempotency replay lookup | create wizard |
//! | guard | 150 | operating system of the host ([`HostSystem`]) | built in |
//! | guard | 200 | host availability and allotment | host allotment |
//! | guard | 300 | currency balance | currency |
//! | effect | 100 | port allocation | port management |
//! | effect | 200 | owner Admin grant ([`OwnerGrant`]) | built in |
//! | effect | 300 | currency debit | currency |
//! | effect | 900 | idempotency record | create wizard |
//!
//! [`register`] is the registration list. It is append-only: a feature adds one line that
//! registers its hook, and leaves the other lines alone.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use anyhow::Context;
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SqlGameServerRepo};
use gw_db::repo::grants::SqlGrantRepo;
use gw_db::{Db, DbError, Tx};

use crate::app::AppState;
use crate::catalog::systems::Systems;
use crate::error::ApiError;
use crate::rbac::manage::grant_owner_in;
use crate::rbac::{Authz, Scope};

/// Guard order of the idempotency replay lookup.
pub const ORDER_IDEMPOTENCY_REPLAY: u32 = 100;
/// Guard order of the check that the game supports the host's operating system.
pub const ORDER_HOST_SYSTEM: u32 = 150;
/// Guard order of the host availability and allotment check.
pub const ORDER_HOST_ALLOTMENT: u32 = 200;
/// Guard order of the currency balance check.
pub const ORDER_CURRENCY_BALANCE: u32 = 300;
/// Effect order of the port allocation.
pub const ORDER_PORT_ALLOCATION: u32 = 100;
/// Effect order of the owner grant.
pub const ORDER_OWNER_GRANT: u32 = 200;
/// Effect order of the currency debit.
pub const ORDER_CURRENCY_DEBIT: u32 = 300;
/// Effect order of the idempotency record.
pub const ORDER_IDEMPOTENCY_RECORD: u32 = 900;

/// A validated create request.
#[derive(Debug, Clone)]
pub struct CreateRequest {
    /// Name of the new server.
    pub name: String,
    /// The host it goes on.
    pub host_id: String,
    /// The game it runs.
    pub game_id: String,
    /// The shared profile it inherits from.
    pub shared_profile_id: Option<String>,
    /// Hidden from lists of users without a grant on it.
    pub is_private: bool,
    /// The creator accepted the game's EULA.
    pub eula_accepted: bool,
    /// Player and memory limits; the game's definition decides which are required.
    pub limits: super::limits::ServerLimits,
    /// Values of the variables the game's definition declares.
    pub variables: std::collections::BTreeMap<String, String>,
}

/// What every hook sees.
#[derive(Debug, Clone)]
pub struct CreateContext {
    /// The creating actor.
    pub authz: Authz,
    /// The validated request.
    pub request: CreateRequest,
    /// The `Idempotency-Key` header, when the client sent one.
    pub idempotency_key: Option<String>,
    /// The id the new server gets.
    pub server_id: String,
    /// The id of the `server_install` activity the create answers with.
    pub activity_id: String,
}

impl CreateContext {
    /// The creator's account id.
    pub fn actor_id(&self) -> Option<&str> {
        self.authz.account_id()
    }
}

/// The 202 of an earlier create, returned again for a replayed request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replay {
    /// The server the earlier request created.
    pub server_id: String,
    /// Its install activity.
    pub activity_id: String,
}

/// What a guard decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardOutcome {
    /// Carry on with the create.
    Proceed,
    /// Answer with the earlier create instead; nothing is written.
    Replay(Replay),
}

/// Why a hook stopped the create.
#[derive(Debug)]
pub enum HookError {
    /// A refusal for the caller, such as 409 or 402.
    Reject(ApiError),
    /// The database failed.
    Db(DbError),
}

impl From<DbError> for HookError {
    fn from(error: DbError) -> Self {
        Self::Db(error)
    }
}

impl From<ApiError> for HookError {
    fn from(error: ApiError) -> Self {
        Self::Reject(error)
    }
}

/// Boxed future of a create hook.
pub type HookFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, HookError>> + Send + 'a>>;

/// A read-only check before the server is inserted.
pub trait CreateGuard: Send + Sync + fmt::Debug {
    /// Position among the guards; see the module table.
    fn order(&self) -> u32;
    /// Short name for logs.
    fn name(&self) -> &'static str;
    /// Check the create inside its transaction.
    fn check<'a>(&'a self, tx: &'a mut Tx, ctx: &'a CreateContext) -> HookFuture<'a, GuardOutcome>;
}

/// A write that belongs to the new server, after it is inserted.
pub trait CreateEffect: Send + Sync + fmt::Debug {
    /// Position among the effects; see the module table.
    fn order(&self) -> u32;
    /// Short name for logs.
    fn name(&self) -> &'static str;
    /// Apply the effect inside the create's transaction.
    fn apply<'a>(
        &'a self,
        tx: &'a mut Tx,
        ctx: &'a CreateContext,
        server: &'a GameServerRow,
    ) -> HookFuture<'a, ()>;
}

/// The registered guards and effects, each list kept in ascending order.
#[derive(Debug, Default, Clone)]
pub struct CreateHooks {
    guards: Vec<Arc<dyn CreateGuard>>,
    effects: Vec<Arc<dyn CreateEffect>>,
}

impl CreateHooks {
    /// No hooks.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a guard; it runs after the registered guards of a lower or equal order.
    pub fn guard(&mut self, guard: Arc<dyn CreateGuard>) {
        let at = self.guards.partition_point(|g| g.order() <= guard.order());
        self.guards.insert(at, guard);
    }

    /// Add an effect; it runs after the registered effects of a lower or equal order.
    pub fn effect(&mut self, effect: Arc<dyn CreateEffect>) {
        let at = self
            .effects
            .partition_point(|e| e.order() <= effect.order());
        self.effects.insert(at, effect);
    }

    /// The guards in running order.
    pub fn guards(&self) -> &[Arc<dyn CreateGuard>] {
        &self.guards
    }

    /// The effects in running order.
    pub fn effects(&self) -> &[Arc<dyn CreateEffect>] {
        &self.effects
    }

    /// Run the guards; the first replay wins.
    pub async fn run_guards(
        &self,
        tx: &mut Tx,
        ctx: &CreateContext,
    ) -> Result<GuardOutcome, HookError> {
        for guard in &self.guards {
            if let GuardOutcome::Replay(replay) = guard.check(tx, ctx).await? {
                return Ok(GuardOutcome::Replay(replay));
            }
        }
        Ok(GuardOutcome::Proceed)
    }

    /// Run the effects.
    pub async fn run_effects(
        &self,
        tx: &mut Tx,
        ctx: &CreateContext,
        server: &GameServerRow,
    ) -> Result<(), HookError> {
        for effect in &self.effects {
            effect.apply(tx, ctx, server).await?;
        }
        Ok(())
    }
}

/// Makes the creator the owner of the new server: the Admin level on it. The grant cache
/// entry of the owner is dropped after the commit.
#[derive(Debug, Clone)]
pub struct OwnerGrant {
    grants: SqlGrantRepo,
}

impl OwnerGrant {
    /// The effect over `db`.
    pub fn new(db: Db) -> Self {
        Self {
            grants: SqlGrantRepo::new(db),
        }
    }
}

impl CreateEffect for OwnerGrant {
    fn order(&self) -> u32 {
        ORDER_OWNER_GRANT
    }

    fn name(&self) -> &'static str {
        "owner_grant"
    }

    fn apply<'a>(
        &'a self,
        tx: &'a mut Tx,
        ctx: &'a CreateContext,
        server: &'a GameServerRow,
    ) -> HookFuture<'a, ()> {
        Box::pin(async move {
            let Some(owner) = ctx.actor_id() else {
                return Err(HookError::Reject(ApiError::Forbidden(
                    "only an account can own a server".into(),
                )));
            };
            let key = Scope::server(server.id.clone()).key().clone();
            grant_owner_in(tx, &self.grants, &key, owner).await?;
            Ok(())
        })
    }
}

/// Refuses a host whose operating system the game does not support. The service checks the same
/// before it prepares the create; this one runs in the transaction, so a change of the game's
/// systems at the same moment cannot slip through.
#[derive(Debug, Clone)]
pub struct HostSystem {
    servers: SqlGameServerRepo,
}

impl HostSystem {
    /// The guard over `db`.
    pub fn new(db: Db) -> Self {
        Self {
            servers: SqlGameServerRepo::new(db),
        }
    }
}

impl CreateGuard for HostSystem {
    fn order(&self) -> u32 {
        ORDER_HOST_SYSTEM
    }

    fn name(&self) -> &'static str {
        "host_system"
    }

    fn check<'a>(&'a self, tx: &'a mut Tx, ctx: &'a CreateContext) -> HookFuture<'a, GuardOutcome> {
        Box::pin(async move {
            let request = &ctx.request;
            let found = self
                .servers
                .placement_in(tx, &request.game_id, &request.host_id)
                .await?;
            Systems {
                windows: found.supports_windows,
                linux: found.supports_linux,
            }
            .check_host("the game", &found.os)?;
            Ok(GuardOutcome::Proceed)
        })
    }
}

/// The registration list: every create hook, one line per feature. Append-only.
pub fn register(hooks: &mut CreateHooks, state: &AppState) -> anyhow::Result<()> {
    let db = state.db.clone().context("no database is attached")?;
    hooks.effect(Arc::new(OwnerGrant::new(db.clone())));
    hooks.effect(Arc::new(super::ports::PortAllocator::new(db.clone())));
    hooks.guard(Arc::new(super::idempotency::IdempotencyReplay::new()));
    hooks.effect(Arc::new(super::idempotency::IdempotencyRecord::new()));
    hooks.guard(Arc::new(HostSystem::new(db.clone())));
    crate::hosts::register_create_hooks(hooks, state)?;
    crate::currency::register_create_hooks(hooks, state)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct Named(u32, &'static str);

    impl CreateEffect for Named {
        fn order(&self) -> u32 {
            self.0
        }

        fn name(&self) -> &'static str {
            self.1
        }

        fn apply<'a>(
            &'a self,
            _tx: &'a mut Tx,
            _ctx: &'a CreateContext,
            _server: &'a GameServerRow,
        ) -> HookFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    impl CreateGuard for Named {
        fn order(&self) -> u32 {
            self.0
        }

        fn name(&self) -> &'static str {
            self.1
        }

        fn check<'a>(
            &'a self,
            _tx: &'a mut Tx,
            _ctx: &'a CreateContext,
        ) -> HookFuture<'a, GuardOutcome> {
            Box::pin(async { Ok(GuardOutcome::Proceed) })
        }
    }

    #[test]
    fn hooks_keep_ascending_order_and_registration_order_on_ties() {
        let mut hooks = CreateHooks::new();
        for (order, name) in [(300, "c"), (100, "a"), (200, "b1"), (200, "b2"), (900, "z")] {
            hooks.effect(Arc::new(Named(order, name)));
            hooks.guard(Arc::new(Named(order, name)));
        }
        let effects: Vec<_> = hooks.effects().iter().map(|e| e.name()).collect();
        let guards: Vec<_> = hooks.guards().iter().map(|g| g.name()).collect();
        assert_eq!(effects, ["a", "b1", "b2", "c", "z"]);
        assert_eq!(guards, effects);
    }
}
