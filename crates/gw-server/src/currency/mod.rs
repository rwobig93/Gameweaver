//! The optional server tokens currency.
//!
//! - [`ledger`] records every balance change as a signed ledger row and moves the
//!   materialized balance in the same transaction.
//! - [`policy`] holds the settings, the price of a server and the create hooks.
//! - [`Currency`] is the service behind the API and the ownership and deletion hooks.
//!
//! Games carry a cost (`games.currency_cost`). Creating a server on a host the creator does
//! not own debits it; deleting the server refunds the charge once; transferring ownership
//! moves the charge to the new owner when `currency.transfer_moves_cost` is on.

pub mod ledger;
pub mod policy;

use std::net::IpAddr;
use std::sync::Arc;

use anyhow::Context;
use gw_db::DbError;
use gw_db::repo::currency::{CurrencyRepo, TransactionRow};
use gw_db::repo::game_servers::GameServerRow;
use serde_json::json;

pub use ledger::{Entry, Ledger, LedgerError, MAX_AMOUNT, Moved};
pub use policy::Config;

use crate::app::AppState;
use crate::audit::{AuditActor, AuditEvent};
use crate::auth::{AuthState, now, timestamp};
use crate::error::ApiError;
use crate::rbac::Authz;
use crate::rbac::manage::audit_actor;
use crate::servers::create::{CreateHooks, HookError, HookFuture};
use crate::servers::service::{ServerRemoval, ServerService};
use crate::settings::{SettingDef, SettingKind, Settings, SettingsRegistry};

/// Setting: whether the currency is in use.
pub const ENABLED: &str = "currency.enabled";
/// Setting: what the currency is called.
pub const NAME: &str = "currency.name";
/// Setting: what a new account starts with.
pub const STARTING_BALANCE: &str = "currency.starting_balance";
/// Setting: whether creators pay on hosts they own.
pub const CHARGE_OWN_HOSTS: &str = "currency.charge_own_hosts";
/// Setting: whether an ownership transfer moves the cost to the new owner.
pub const TRANSFER_MOVES_COST: &str = "currency.transfer_moves_cost";
/// The currency name until a setting changes it.
pub const DEFAULT_NAME: &str = "Server Tokens";

/// Longest currency name.
const MAX_NAME: usize = 32;

/// Register the currency settings.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(SettingDef::boolean(
        ENABLED,
        false,
        "Charge a cost per game when a server is created and refund it on delete",
    ));
    registry.add(SettingDef::new(
        NAME,
        SettingKind::String {
            max_len: MAX_NAME,
            check: None,
        },
        json!(DEFAULT_NAME),
        "What the currency is called",
    ));
    registry.add(SettingDef::new(
        STARTING_BALANCE,
        SettingKind::Int {
            min: 0,
            max: MAX_AMOUNT,
        },
        json!(3),
        "What a new account starts with",
    ));
    registry.add(SettingDef::boolean(
        CHARGE_OWN_HOSTS,
        false,
        "Charge creators on hosts they own too",
    ));
    registry.add(SettingDef::boolean(
        TRANSFER_MOVES_COST,
        true,
        "Move the cost of a server to its new owner when ownership is transferred",
    ));
}

/// Where the currency settings are read from; the currency is off without a store.
#[derive(Clone)]
pub struct ConfigSource(Option<Arc<Settings>>);

impl ConfigSource {
    /// The settings of `state`.
    pub fn of(state: &AppState) -> Self {
        Self(state.settings.clone())
    }

    /// The settings now.
    pub fn config(&self) -> Config {
        Config::read(self.0.as_deref())
    }
}

impl std::fmt::Debug for ConfigSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigSource").finish_non_exhaustive()
    }
}

/// Register the create guard and effect; called once by the create hook list.
pub fn register_create_hooks(hooks: &mut CreateHooks, state: &AppState) -> anyhow::Result<()> {
    let db = state.db.clone().context("no database is attached")?;
    let source = ConfigSource::of(state);
    hooks.guard(Arc::new(policy::CurrencyBalance::new(
        db.clone(),
        source.clone(),
    )));
    hooks.effect(Arc::new(policy::CurrencyDebit::new(db, source)));
    Ok(())
}

/// Attach the refund on server removal to `service`.
pub fn register(service: &Arc<ServerService>, state: &AppState) {
    if let Ok(currency) = Currency::of(state) {
        service.register_removal(Arc::new(Refund { currency }));
    }
}

/// A page of one account's ledger.
#[derive(Debug, Clone)]
pub struct Statement {
    /// The settings now.
    pub config: Config,
    /// The balance; what the account would start with before it has one.
    pub balance: i64,
    /// How many rows the account has.
    pub total: i64,
    /// The rows of the page, newest first.
    pub entries: Vec<TransactionRow>,
}

/// The currency service.
#[derive(Debug, Clone)]
pub struct Currency {
    ledger: Ledger,
    settings: ConfigSource,
    auth: Arc<AuthState>,
}

impl Currency {
    /// The service of `state`.
    pub fn of(state: &AppState) -> Result<Self, ApiError> {
        Ok(Self {
            ledger: Ledger::new(state.db()?.clone()),
            settings: ConfigSource::of(state),
            auth: Arc::clone(&state.auth),
        })
    }

    /// The ledger.
    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    /// The settings now.
    pub fn config(&self) -> Config {
        self.settings.config()
    }

    /// The balance and a page of the ledger of `user_id`. Nothing is read or granted while
    /// the currency is off.
    pub async fn statement(
        &self,
        user_id: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Statement, ApiError> {
        let config = self.config();
        if !config.enabled {
            return Ok(Statement {
                config,
                balance: 0,
                total: 0,
                entries: Vec::new(),
            });
        }
        let starting = config.starting_balance;
        let (ledger, id) = (self.ledger.clone(), user_id.to_owned());
        let balance = self
            .ledger
            .transaction(move |tx| Box::pin(async move { ledger.open_in(tx, &id, starting).await }))
            .await
            .map_err(|e| policy::api_error(e, &config.name))?;
        let repo = self.ledger.repo();
        let entries = repo
            .list(user_id, limit, offset)
            .await
            .map_err(ApiError::internal)?;
        let total = repo.count(user_id).await.map_err(ApiError::internal)?;
        Ok(Statement {
            config,
            balance,
            total,
            entries,
        })
    }

    /// What the account can spend: its balance, or the starting balance before it has one.
    pub async fn available(&self, user_id: &str) -> Result<i64, ApiError> {
        let config = self.config();
        Ok(self
            .ledger
            .repo()
            .balance(user_id)
            .await
            .map_err(ApiError::internal)?
            .unwrap_or(config.starting_balance))
    }

    /// Change the balance of `user_id` by `amount` (1 to 1,000,000 either way). 409 while
    /// the currency is off; 402 when a debit exceeds the balance.
    pub async fn adjust(
        &self,
        authz: &Authz,
        user_id: &str,
        amount: i64,
        note: &str,
        ip: IpAddr,
    ) -> Result<i64, ApiError> {
        let config = self.config();
        if !config.enabled {
            return Err(ApiError::Coded {
                status: axum::http::StatusCode::CONFLICT,
                code: "currency_disabled",
                message: "the currency is not enabled".into(),
            });
        }
        let (ledger, user, actor, text, starting) = (
            self.ledger.clone(),
            user_id.to_owned(),
            authz.account_id().map(str::to_owned),
            note.to_owned(),
            config.starting_balance,
        );
        let balance = self
            .ledger
            .transaction(move |tx| {
                Box::pin(async move {
                    ledger
                        .adjust_in(tx, &user, amount, actor.as_deref(), &text, starting)
                        .await
                })
            })
            .await
            .map_err(|e| match e {
                LedgerError::Db(DbError::Conflict) => ApiError::not_found("no such user"),
                other => policy::api_error(other, &config.name),
            })?;
        self.auth.audit(
            AuditEvent::new("currency.adjust", audit_actor(authz))
                .target("user", user_id)
                .ip(ip)
                .summary(format!(
                    "adjusted the balance of user {user_id} by {amount}, now {balance}"
                )),
        );
        Ok(balance)
    }

    /// Set the cost of one server of `game_id` (0 to 1,000,000); 404 for an unknown game.
    pub async fn set_game_cost(
        &self,
        authz: &Authz,
        game_id: &str,
        cost: i64,
        ip: IpAddr,
    ) -> Result<(), ApiError> {
        if !(0..=MAX_AMOUNT).contains(&cost) {
            return Err(ApiError::Validation(
                "the cost must be between 0 and 1,000,000".into(),
            ));
        }
        let (repo, id, at) = (
            self.ledger.repo().clone(),
            game_id.to_owned(),
            timestamp(now()),
        );
        let found = self
            .ledger
            .transaction(move |tx| {
                Box::pin(async move { Ok(repo.set_game_cost_in(tx, &id, cost, &at).await?) })
            })
            .await
            .map_err(|e| policy::api_error(e, DEFAULT_NAME))?;
        if !found {
            return Err(ApiError::not_found("no such game"));
        }
        self.auth.audit(
            AuditEvent::new("game.currency_cost", audit_actor(authz))
                .target("game", game_id)
                .ip(ip)
                .summary(format!("set the server cost of game {game_id} to {cost}")),
        );
        Ok(())
    }

    /// What `creator` pays for a server of `game_id` on `host_id`, and what they can spend.
    pub async fn quote(
        &self,
        game_id: &str,
        host_owner: Option<&str>,
        creator: &str,
    ) -> Result<Quote, ApiError> {
        let config = self.config();
        if !config.enabled {
            return Ok(Quote {
                config,
                cost: 0,
                balance: 0,
            });
        }
        let cost = self
            .ledger
            .repo()
            .game_cost(game_id)
            .await
            .map_err(ApiError::internal)?
            .unwrap_or(0);
        let balance = self.available(creator).await?;
        Ok(Quote {
            cost: config.price(cost, host_owner, creator),
            config,
            balance,
        })
    }

    /// Move the cost of `server` to `new_owner` before ownership changes. 402 when the new
    /// owner cannot pay; 409 when another request consumed the charge first. Returns the
    /// two ledger rows when something moved, the first naming the account that had paid.
    pub async fn move_cost(
        &self,
        authz: Option<&Authz>,
        server: &GameServerRow,
        new_owner: &str,
        ip: Option<IpAddr>,
    ) -> Result<Option<Moved>, ApiError> {
        let config = self.config();
        if !config.enabled || !config.transfer_moves_cost {
            return Ok(None);
        }
        let (ledger, id, to, actor, starting) = (
            self.ledger.clone(),
            server.id.clone(),
            new_owner.to_owned(),
            authz.and_then(|a| a.account_id()).map(str::to_owned),
            config.starting_balance,
        );
        let moved = self
            .ledger
            .transaction(move |tx| {
                Box::pin(async move {
                    ledger
                        .move_charge_in(
                            tx,
                            ledger::ENTITY_SERVER,
                            &id,
                            &to,
                            actor.as_deref(),
                            starting,
                        )
                        .await
                })
            })
            .await
            .map_err(|e| match e {
                LedgerError::Db(DbError::Conflict) => ApiError::not_found("no such user"),
                other => policy::api_error(other, &config.name),
            })?;
        let Some(moved) = moved else {
            return Ok(None);
        };
        let mut event = AuditEvent::new(
            "currency.transfer",
            authz.map_or(AuditActor::System { name: "currency" }, audit_actor),
        )
        .target("server", &server.id)
        .summary(format!(
            "moved the cost of server {} ({}) from user {} to user {}",
            crate::audit::summary::label(&server.name),
            moved.inn.amount.abs(),
            moved.out.user_id,
            moved.inn.user_id
        ));
        if let Some(ip) = ip {
            event = event.ip(ip);
        }
        self.auth.audit(event);
        Ok(Some(moved))
    }

    /// Give back the open charge of a removed server, once.
    async fn refund(&self, server: &GameServerRow) -> Result<(), HookError> {
        let (ledger, id) = (self.ledger.clone(), server.id.clone());
        let refunded = self
            .ledger
            .transaction(move |tx| {
                Box::pin(
                    async move { ledger.refund_in(tx, ledger::ENTITY_SERVER, &id, None).await },
                )
            })
            .await
            .map_err(|e| match e {
                LedgerError::Db(error) => HookError::Db(error),
                other => HookError::Reject(policy::api_error(other, DEFAULT_NAME)),
            })?;
        if let Some(row) = refunded {
            self.auth.audit(
                AuditEvent::new("currency.refund", AuditActor::System { name: "currency" })
                    .target("server", &server.id)
                    .summary(format!(
                        "refunded {} to user {} for deleted server {}",
                        row.amount,
                        row.user_id,
                        crate::audit::summary::label(&server.name)
                    )),
            );
        }
        Ok(())
    }
}

/// The price of a create and what the creator can spend.
#[derive(Debug, Clone)]
pub struct Quote {
    /// The settings now.
    pub config: Config,
    /// What the creator pays; 0 while the currency is off or the host is exempt.
    pub cost: i64,
    /// What the creator can spend.
    pub balance: i64,
}

impl Quote {
    /// Whether the creator can pay.
    pub fn affordable(&self) -> bool {
        self.cost <= self.balance
    }
}

#[derive(Debug)]
struct Refund {
    currency: Currency,
}

impl ServerRemoval for Refund {
    fn removed<'a>(
        &'a self,
        server: &'a GameServerRow,
        _delete_backups: bool,
    ) -> HookFuture<'a, ()> {
        Box::pin(async move { self.currency.refund(server).await })
    }
}
