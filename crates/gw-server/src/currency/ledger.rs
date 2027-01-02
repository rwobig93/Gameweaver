//! The ledger operations: every balance change is one signed ledger row plus a conditional
//! update of the materialized balance, in the caller's transaction.
//!
//! The operations that take a [`Tx`] must run inside a transaction that is rolled back when
//! they fail: a failed debit leaves nothing behind, but a later error in the same
//! transaction must not keep an earlier row. [`Ledger::transaction`] does that and hands the
//! typed error back; create hooks return the error and the create rolls back.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use gw_db::repo::currency::{
    CurrencyRepo, KIND_ADMIN_ADJUST, KIND_DELETE_REFUND, KIND_GRANT, KIND_TRANSFER_IN,
    KIND_TRANSFER_OUT, SqlCurrencyRepo, TransactionRow,
};
use gw_db::{Db, DbError, Tx};

use crate::auth::{now, timestamp};

/// Largest cost of a server and largest single adjustment or grant.
pub const MAX_AMOUNT: i64 = 1_000_000;
/// The entity type of game servers.
pub const ENTITY_SERVER: &str = "server";
/// Longest note on a ledger row.
pub const MAX_NOTE: usize = 256;

/// Why a ledger operation failed.
#[derive(Debug)]
pub enum LedgerError {
    /// The amount is zero or outside 1 to 1,000,000 in magnitude.
    Invalid(&'static str),
    /// The balance cannot cover the debit.
    Insufficient,
    /// The credit would exceed the largest balance.
    Overflow,
    /// Another transfer or refund consumed the charge first.
    ChargeMoved,
    /// The database failed.
    Db(DbError),
}

impl From<DbError> for LedgerError {
    fn from(error: DbError) -> Self {
        Self::Db(error)
    }
}

impl std::fmt::Display for LedgerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(why) => f.write_str(why),
            Self::Insufficient => f.write_str("the balance is too low"),
            Self::Overflow => f.write_str("the balance would overflow"),
            Self::ChargeMoved => f.write_str("the charge was moved by another request"),
            Self::Db(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for LedgerError {}

/// Boxed future of a ledger step.
pub type LedgerFuture<'t, T> = Pin<Box<dyn Future<Output = Result<T, LedgerError>> + Send + 't>>;

/// One balance change to record.
#[derive(Debug, Clone)]
pub struct Entry {
    /// The account whose balance changes.
    pub user_id: String,
    /// One of the `KIND_*` values.
    pub kind: &'static str,
    /// What it is about; empty for none.
    pub entity_type: String,
    /// The entity's id; empty for none.
    pub entity_id: String,
    /// The signed change; a debit is negative.
    pub amount: i64,
    /// The charge this entry refunds or moves.
    pub refund_of: Option<String>,
    /// The account that caused it.
    pub actor_id: Option<String>,
    /// Free text.
    pub note: String,
}

/// The two rows of a moved charge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moved {
    /// The previous holder gets the cost back.
    pub out: TransactionRow,
    /// The new holder pays it.
    pub inn: TransactionRow,
}

/// Ledger operations over one database.
#[derive(Debug, Clone)]
pub struct Ledger {
    db: Db,
    repo: SqlCurrencyRepo,
}

impl Ledger {
    /// The ledger of `db`.
    pub fn new(db: Db) -> Self {
        Self {
            repo: SqlCurrencyRepo::new(db.clone()),
            db,
        }
    }

    /// The repository, for reads outside a transaction.
    pub fn repo(&self) -> &SqlCurrencyRepo {
        &self.repo
    }

    /// Run `f` in a transaction; any [`LedgerError`] rolls it back and comes back as is.
    pub async fn transaction<T, F>(&self, f: F) -> Result<T, LedgerError>
    where
        T: Send + 'static,
        F: for<'t> FnOnce(&'t mut Tx) -> LedgerFuture<'t, T> + Send + 'static,
    {
        let slot: Arc<Mutex<Option<LedgerError>>> = Arc::new(Mutex::new(None));
        let stash = Arc::clone(&slot);
        let outcome = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    match f(tx).await {
                        Ok(value) => Ok(value),
                        Err(LedgerError::Db(error)) => Err(error),
                        Err(other) => {
                            *stash.lock().unwrap_or_else(PoisonError::into_inner) = Some(other);
                            Err(DbError::Conflict)
                        }
                    }
                })
            })
            .await;
        match outcome {
            Ok(value) => Ok(value),
            Err(error) => Err(slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .unwrap_or(LedgerError::Db(error))),
        }
    }

    /// Make sure `user_id` has a balance row. A new one starts at `starting` with a `grant`
    /// ledger row. Returns the balance.
    pub async fn open_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        starting: i64,
    ) -> Result<i64, LedgerError> {
        let starting = starting.clamp(0, MAX_AMOUNT);
        if self.repo.open_balance_in(tx, user_id, starting).await? && starting > 0 {
            self.record_in(
                tx,
                &Entry {
                    user_id: user_id.to_owned(),
                    kind: KIND_GRANT,
                    entity_type: String::new(),
                    entity_id: String::new(),
                    amount: starting,
                    refund_of: None,
                    actor_id: None,
                    note: "starting balance".into(),
                },
            )
            .await?;
        }
        Ok(self.repo.balance_in(tx, user_id).await?.unwrap_or(0))
    }

    /// What `user_id` can spend: the balance, or `starting` before the account has one.
    pub async fn available_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        starting: i64,
    ) -> Result<i64, LedgerError> {
        Ok(self
            .repo
            .balance_in(tx, user_id)
            .await?
            .unwrap_or(starting.clamp(0, MAX_AMOUNT)))
    }

    /// Record `entry` and move the balance by its amount. `None` when the entry's
    /// `refund_of` was already used: nothing changed then.
    pub async fn apply_in(
        &self,
        tx: &mut Tx,
        entry: &Entry,
    ) -> Result<Option<TransactionRow>, LedgerError> {
        if entry.amount == 0 || entry.amount.unsigned_abs() > MAX_AMOUNT.unsigned_abs() {
            return Err(LedgerError::Invalid(
                "the amount must be between 1 and 1,000,000 in either direction",
            ));
        }
        let Some(row) = self.record_in(tx, entry).await? else {
            return Ok(None);
        };
        if entry.amount < 0 {
            if !self
                .repo
                .debit_in(tx, &entry.user_id, entry.amount.abs())
                .await?
            {
                return Err(LedgerError::Insufficient);
            }
        } else if !self
            .repo
            .credit_in(tx, &entry.user_id, entry.amount)
            .await?
        {
            return Err(LedgerError::Overflow);
        }
        Ok(Some(row))
    }

    async fn record_in(
        &self,
        tx: &mut Tx,
        entry: &Entry,
    ) -> Result<Option<TransactionRow>, LedgerError> {
        let row = TransactionRow {
            id: gw_db::new_id(),
            at: timestamp(now()),
            user_id: entry.user_id.clone(),
            kind: entry.kind.to_owned(),
            entity_type: entry.entity_type.clone(),
            entity_id: entry.entity_id.clone(),
            amount: entry.amount,
            refund_of: entry.refund_of.clone(),
            actor_id: entry.actor_id.clone(),
            note: entry.note.chars().take(MAX_NOTE).collect(),
        };
        Ok(self.repo.insert_in(tx, &row).await?.then_some(row))
    }

    /// Change the balance of `user_id` by `amount` on behalf of an administrator.
    pub async fn adjust_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        amount: i64,
        actor_id: Option<&str>,
        note: &str,
        starting: i64,
    ) -> Result<i64, LedgerError> {
        self.open_in(tx, user_id, starting).await?;
        self.apply_in(
            tx,
            &Entry {
                user_id: user_id.to_owned(),
                kind: KIND_ADMIN_ADJUST,
                entity_type: String::new(),
                entity_id: String::new(),
                amount,
                refund_of: None,
                actor_id: actor_id.map(str::to_owned),
                note: note.to_owned(),
            },
        )
        .await?;
        Ok(self.repo.balance_in(tx, user_id).await?.unwrap_or(0))
    }

    /// Give the open charge of an entity back to whoever paid it. `None` when the entity has
    /// no open charge, so a second call is a no-op.
    pub async fn refund_in(
        &self,
        tx: &mut Tx,
        entity_type: &str,
        entity_id: &str,
        actor_id: Option<&str>,
    ) -> Result<Option<TransactionRow>, LedgerError> {
        let Some(charge) = self.repo.open_charge_in(tx, entity_type, entity_id).await? else {
            return Ok(None);
        };
        self.apply_in(
            tx,
            &Entry {
                user_id: charge.user_id.clone(),
                kind: KIND_DELETE_REFUND,
                entity_type: entity_type.to_owned(),
                entity_id: entity_id.to_owned(),
                amount: charge.amount.saturating_neg(),
                refund_of: Some(charge.id),
                actor_id: actor_id.map(str::to_owned),
                note: String::new(),
            },
        )
        .await
    }

    /// Move the open charge of an entity to `to`: the payer gets it back and `to` pays it.
    /// `None` when the entity has no open charge or `to` already pays it. Both balances change
    /// in the order of their account ids, so two moves in opposite directions wait for each
    /// other instead of deadlocking on PostgreSQL.
    pub async fn move_charge_in(
        &self,
        tx: &mut Tx,
        entity_type: &str,
        entity_id: &str,
        to: &str,
        actor_id: Option<&str>,
        starting: i64,
    ) -> Result<Option<Moved>, LedgerError> {
        let Some(charge) = self.repo.open_charge_in(tx, entity_type, entity_id).await? else {
            return Ok(None);
        };
        if charge.user_id == to {
            return Ok(None);
        }
        let (cost, from) = (charge.amount.saturating_neg(), charge.user_id.as_str());
        self.open_in(tx, to, starting).await?;
        let entry =
            |user: &str, kind: &'static str, amount: i64, refund_of: Option<String>| Entry {
                user_id: user.to_owned(),
                kind,
                entity_type: entity_type.to_owned(),
                entity_id: entity_id.to_owned(),
                amount,
                refund_of,
                actor_id: actor_id.map(str::to_owned),
                note: String::new(),
            };
        let inn = entry(to, KIND_TRANSFER_IN, charge.amount, None);
        let out = entry(from, KIND_TRANSFER_OUT, cost, Some(charge.id.clone()));
        let (inn, out) = if to < from {
            let inn = self.apply_in(tx, &inn).await?;
            (inn, self.apply_in(tx, &out).await?)
        } else {
            let out = self.apply_in(tx, &out).await?;
            (self.apply_in(tx, &inn).await?, out)
        };
        match (out, inn) {
            (Some(out), Some(inn)) => Ok(Some(Moved { out, inn })),
            // Another transfer or refund consumed the charge first; undo this attempt.
            _ => Err(LedgerError::ChargeMoved),
        }
    }
}
