//! When currency applies: the settings, the price of a server and the create hooks that
//! check and take it.
//!
//! A server costs its game's `currency_cost` when it is created on a host the creator does
//! not own, or on any host when `currency.charge_own_hosts` is on. Nothing is checked or
//! charged while `currency.enabled` is off.

use axum::http::StatusCode;
use gw_db::repo::currency::{CurrencyRepo, KIND_CREATE, SqlCurrencyRepo};
use gw_db::repo::game_servers::GameServerRow;
use gw_db::repo::hosts::{HostRepo, SqlHostRepo};
use gw_db::{Db, DbError, Tx};

use super::ledger::{ENTITY_SERVER, Entry, Ledger, LedgerError};
use super::{CHARGE_OWN_HOSTS, ConfigSource, ENABLED, NAME, STARTING_BALANCE, TRANSFER_MOVES_COST};
use crate::error::ApiError;
use crate::servers::create::{
    CreateContext, CreateEffect, CreateGuard, GuardOutcome, HookError, HookFuture,
    ORDER_CURRENCY_BALANCE, ORDER_CURRENCY_DEBIT,
};
use crate::settings::Settings;

/// The currency settings at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Whether the currency is in use.
    pub enabled: bool,
    /// What the currency is called.
    pub name: String,
    /// What a new account starts with.
    pub starting_balance: i64,
    /// Whether creators pay on hosts they own.
    pub charge_own_hosts: bool,
    /// Whether an ownership transfer moves the cost to the new owner.
    pub transfer_moves_cost: bool,
}

impl Config {
    /// The currency switched off.
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            name: super::DEFAULT_NAME.to_owned(),
            starting_balance: 0,
            charge_own_hosts: false,
            transfer_moves_cost: false,
        }
    }

    /// Read the settings; without a settings store the currency is off.
    pub fn read(settings: Option<&Settings>) -> Self {
        let Some(settings) = settings else {
            return Self::disabled();
        };
        Self {
            enabled: settings.get::<bool>(ENABLED).unwrap_or(false),
            name: settings
                .get::<String>(NAME)
                .unwrap_or_else(|_| super::DEFAULT_NAME.to_owned()),
            starting_balance: settings.get::<i64>(STARTING_BALANCE).unwrap_or(0),
            charge_own_hosts: settings.get::<bool>(CHARGE_OWN_HOSTS).unwrap_or(false),
            transfer_moves_cost: settings.get::<bool>(TRANSFER_MOVES_COST).unwrap_or(true),
        }
    }

    /// What `creator` pays for a server costing `cost` on a host owned by `host_owner`;
    /// 0 when the currency is off or the host is exempt.
    pub fn price(&self, cost: i64, host_owner: Option<&str>, creator: &str) -> i64 {
        if !self.enabled || cost <= 0 {
            return 0;
        }
        if !self.charge_own_hosts && host_owner == Some(creator) {
            return 0;
        }
        cost
    }
}

/// The refusal for a balance that is too low.
pub fn insufficient(name: &str) -> ApiError {
    ApiError::Coded {
        status: StatusCode::PAYMENT_REQUIRED,
        code: "insufficient_currency",
        message: format!("not enough {name}"),
    }
}

/// Map a ledger failure to what the caller sees.
pub fn api_error(error: LedgerError, name: &str) -> ApiError {
    match error {
        LedgerError::Invalid(why) => ApiError::Validation(why.to_owned()),
        LedgerError::Insufficient => insufficient(name),
        LedgerError::Overflow => ApiError::Conflict("the balance would overflow".into()),
        LedgerError::ChargeMoved => {
            ApiError::Conflict("the cost was moved by another request, try again".into())
        }
        LedgerError::Db(error) => ApiError::internal(error),
    }
}

fn hook_error(error: LedgerError, name: &str) -> HookError {
    match error {
        LedgerError::Db(error) => HookError::Db(error),
        other => HookError::Reject(api_error(other, name)),
    }
}

/// What `creator` pays for a server of `game_id` on `host_id`, read inside `tx`.
pub async fn price_in(
    tx: &mut Tx,
    repo: &SqlCurrencyRepo,
    hosts: &SqlHostRepo,
    config: &Config,
    game_id: &str,
    host_id: &str,
    creator: &str,
) -> Result<i64, DbError> {
    if !config.enabled {
        return Ok(0);
    }
    let cost = repo.game_cost_in(tx, game_id).await?.unwrap_or(0);
    let owner = match hosts.get_in(tx, host_id).await {
        Ok(host) => host.owner_id,
        Err(DbError::NotFound) => None,
        Err(error) => return Err(error),
    };
    Ok(config.price(cost, owner.as_deref(), creator))
}

/// Refuses a create the creator cannot afford. It reads only; the debit is
/// [`CurrencyDebit`].
#[derive(Debug, Clone)]
pub struct CurrencyBalance {
    ledger: Ledger,
    hosts: SqlHostRepo,
    settings: ConfigSource,
}

impl CurrencyBalance {
    /// The guard over `db`.
    pub fn new(db: Db, settings: ConfigSource) -> Self {
        Self {
            ledger: Ledger::new(db.clone()),
            hosts: SqlHostRepo::new(db),
            settings,
        }
    }
}

impl CreateGuard for CurrencyBalance {
    fn order(&self) -> u32 {
        ORDER_CURRENCY_BALANCE
    }

    fn name(&self) -> &'static str {
        "currency_balance"
    }

    fn check<'a>(&'a self, tx: &'a mut Tx, ctx: &'a CreateContext) -> HookFuture<'a, GuardOutcome> {
        Box::pin(async move {
            let config = self.settings.config();
            let Some(creator) = ctx.actor_id().filter(|_| config.enabled) else {
                return Ok(GuardOutcome::Proceed);
            };
            let price = price_in(
                tx,
                self.ledger.repo(),
                &self.hosts,
                &config,
                &ctx.request.game_id,
                &ctx.request.host_id,
                creator,
            )
            .await?;
            if price > 0
                && self
                    .ledger
                    .available_in(tx, creator, config.starting_balance)
                    .await
                    .map_err(|e| hook_error(e, &config.name))?
                    < price
            {
                return Err(HookError::Reject(insufficient(&config.name)));
            }
            Ok(GuardOutcome::Proceed)
        })
    }
}

/// Takes the price of a create and records it in the ledger, in the create transaction.
#[derive(Debug, Clone)]
pub struct CurrencyDebit {
    ledger: Ledger,
    hosts: SqlHostRepo,
    settings: ConfigSource,
}

impl CurrencyDebit {
    /// The effect over `db`.
    pub fn new(db: Db, settings: ConfigSource) -> Self {
        Self {
            ledger: Ledger::new(db.clone()),
            hosts: SqlHostRepo::new(db),
            settings,
        }
    }
}

impl CreateEffect for CurrencyDebit {
    fn order(&self) -> u32 {
        ORDER_CURRENCY_DEBIT
    }

    fn name(&self) -> &'static str {
        "currency_debit"
    }

    fn apply<'a>(
        &'a self,
        tx: &'a mut Tx,
        ctx: &'a CreateContext,
        server: &'a GameServerRow,
    ) -> HookFuture<'a, ()> {
        Box::pin(async move {
            let config = self.settings.config();
            let Some(creator) = ctx.actor_id().filter(|_| config.enabled) else {
                return Ok(());
            };
            let price = price_in(
                tx,
                self.ledger.repo(),
                &self.hosts,
                &config,
                &server.game_id,
                &server.host_id,
                creator,
            )
            .await?;
            if price == 0 {
                return Ok(());
            }
            let fail = |e| hook_error(e, &config.name);
            self.ledger
                .open_in(tx, creator, config.starting_balance)
                .await
                .map_err(fail)?;
            self.ledger
                .apply_in(
                    tx,
                    &Entry {
                        user_id: creator.to_owned(),
                        kind: KIND_CREATE,
                        entity_type: ENTITY_SERVER.to_owned(),
                        entity_id: server.id.clone(),
                        amount: -price,
                        refund_of: None,
                        actor_id: Some(creator.to_owned()),
                        note: format!("created server {}", server.name),
                    },
                )
                .await
                .map_err(fail)?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(enabled: bool, own: bool) -> Config {
        Config {
            enabled,
            name: "Tokens".into(),
            starting_balance: 3,
            charge_own_hosts: own,
            transfer_moves_cost: true,
        }
    }

    #[test]
    fn price_follows_the_settings_and_the_host_owner() {
        assert_eq!(config(true, false).price(2, Some("other"), "me"), 2);
        assert_eq!(config(true, false).price(2, None, "me"), 2);
        assert_eq!(config(true, false).price(2, Some("me"), "me"), 0);
        assert_eq!(config(true, true).price(2, Some("me"), "me"), 2);
        assert_eq!(config(false, true).price(2, Some("other"), "me"), 0);
        assert_eq!(config(true, true).price(0, Some("other"), "me"), 0);
    }
}
