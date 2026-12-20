//! The server tokens ledger: signed transactions, their materialised balances and the cost
//! of one server per game.
//!
//! Every method runs in the caller's transaction so a balance change and its ledger row
//! commit or roll back together. A balance moves only through conditional updates
//! ([`CurrencyRepo::debit_in`] and [`CurrencyRepo::credit_in`]), so concurrent writers cannot
//! overdraw it or push it past `i64::MAX`. Inserts use `ON CONFLICT DO NOTHING` and report
//! whether the row went in, so a charge that was already refunded does not abort the
//! surrounding transaction.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// A starting grant.
pub const KIND_GRANT: &str = "grant";
/// The charge for creating a server.
pub const KIND_CREATE: &str = "create";
/// The refund of a charge when a server is deleted.
pub const KIND_DELETE_REFUND: &str = "delete_refund";
/// The previous owner of a server gets its cost back.
pub const KIND_TRANSFER_OUT: &str = "ownership_transfer_out";
/// The new owner of a server takes over its cost.
pub const KIND_TRANSFER_IN: &str = "ownership_transfer_in";
/// An administrator changed the balance.
pub const KIND_ADMIN_ADJUST: &str = "admin_adjust";

/// One ledger row.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct TransactionRow {
    /// Row id.
    pub id: String,
    /// When it happened, RFC 3339 UTC with fixed width.
    pub at: String,
    /// The account whose balance it changed.
    pub user_id: String,
    /// One of the `KIND_*` values.
    pub kind: String,
    /// What it is about, such as `server`; empty when nothing.
    pub entity_type: String,
    /// The entity's id; empty when nothing.
    pub entity_id: String,
    /// The signed change; a debit is negative.
    pub amount: i64,
    /// The charge this row refunds or moves.
    pub refund_of: Option<String>,
    /// The account that caused it, when a person did.
    pub actor_id: Option<String>,
    /// Free text of at most 256 characters.
    pub note: String,
}

/// Storage for the ledger.
pub trait CurrencyRepo: Send + Sync {
    /// Create the balance row of `user_id` with `starting` when it does not exist yet;
    /// `true` when it was created.
    fn open_balance_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        starting: i64,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// The balance of `user_id`, `None` before the account has one.
    fn balance_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
    ) -> impl Future<Output = Result<Option<i64>, DbError>> + Send;
    /// The balance of `user_id` outside a transaction.
    fn balance(&self, user_id: &str) -> impl Future<Output = Result<Option<i64>, DbError>> + Send;
    /// Take `amount` (positive) from the balance when it holds at least that much; `false`
    /// when it does not or there is no balance row.
    fn debit_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        amount: i64,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Add `amount` (positive) to the balance when the sum stays within `i64`; `false` when
    /// it would not or there is no balance row.
    fn credit_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        amount: i64,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Insert `row`; `false` when its `refund_of` was already used by another row.
    fn insert_in(
        &self,
        tx: &mut Tx,
        row: &TransactionRow,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// The newest charge (`create` or `ownership_transfer_in`) of the entity that no row
    /// refunds or moves yet.
    fn open_charge_in(
        &self,
        tx: &mut Tx,
        entity_type: &str,
        entity_id: &str,
    ) -> impl Future<Output = Result<Option<TransactionRow>, DbError>> + Send;
    /// The rows of `user_id`, newest first.
    fn list(
        &self,
        user_id: &str,
        limit: i64,
        offset: i64,
    ) -> impl Future<Output = Result<Vec<TransactionRow>, DbError>> + Send;
    /// How many rows `user_id` has.
    fn count(&self, user_id: &str) -> impl Future<Output = Result<i64, DbError>> + Send;
    /// The sum of the amounts of `user_id`; `None` when the account has no rows.
    fn ledger_sum(
        &self,
        user_id: &str,
    ) -> impl Future<Output = Result<Option<i64>, DbError>> + Send;
    /// The cost of one server of `game_id`, `None` for an unknown game.
    fn game_cost_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
    ) -> impl Future<Output = Result<Option<i64>, DbError>> + Send;
    /// The cost of one server of `game_id` outside a transaction.
    fn game_cost(&self, game_id: &str)
    -> impl Future<Output = Result<Option<i64>, DbError>> + Send;
    /// Set the cost of `game_id`; `false` for an unknown game. [`DbError::Conflict`] outside
    /// 0 to 1,000,000.
    fn set_game_cost_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        cost: i64,
        at: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
}

/// [`CurrencyRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlCurrencyRepo {
    db: Db,
}

impl SqlCurrencyRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

mod sql {
    pub const OPEN_BALANCE: &str = "INSERT INTO currency_balances (user_id, balance) \
        VALUES ($1, $2) ON CONFLICT DO NOTHING";
    pub const BALANCE: &str = "SELECT balance FROM currency_balances WHERE user_id = $1";
    pub const DEBIT: &str = "UPDATE currency_balances SET balance = balance - $2 \
        WHERE user_id = $1 AND balance >= $2";
    pub const CREDIT: &str = "UPDATE currency_balances SET balance = balance + $2 \
        WHERE user_id = $1 AND balance <= $3";
    pub const INSERT: &str = "INSERT INTO currency_transactions \
        (id, at, user_id, kind, entity_type, entity_id, amount, refund_of, actor_id, note) \
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) ON CONFLICT DO NOTHING";
    pub const OPEN_CHARGE: &str = "SELECT id, at, user_id, kind, entity_type, entity_id, amount, \
        refund_of, actor_id, note FROM currency_transactions t \
        WHERE entity_type = $1 AND entity_id = $2 \
        AND kind IN ('create', 'ownership_transfer_in') \
        AND NOT EXISTS (SELECT 1 FROM currency_transactions r WHERE r.refund_of = t.id) \
        ORDER BY at DESC, id DESC LIMIT 1";
    pub const LIST: &str = "SELECT id, at, user_id, kind, entity_type, entity_id, amount, \
        refund_of, actor_id, note FROM currency_transactions WHERE user_id = $1 \
        ORDER BY at DESC, id DESC LIMIT $2 OFFSET $3";
    pub const COUNT: &str = "SELECT COUNT(*) FROM currency_transactions WHERE user_id = $1";
    pub const SUM: &str = "SELECT CAST(SUM(amount) AS BIGINT) FROM currency_transactions \
        WHERE user_id = $1";
    pub const GAME_COST: &str = "SELECT currency_cost FROM games WHERE id = $1";
    pub const SET_GAME_COST: &str = "UPDATE games SET currency_cost = $2, updated_at = $3 \
        WHERE id = $1";
}

macro_rules! in_tx {
    ($tx:expr, |$conn:ident| $body:expr) => {
        match $tx.conn() {
            TxConn::Sqlite($conn) => $body,
            TxConn::Postgres($conn) => $body,
        }
    };
}

macro_rules! on_db {
    ($db:expr, |$exec:ident| $body:expr) => {
        match $db {
            Db::Sqlite(p) => {
                let $exec = &p.reader;
                $body
            }
            Db::Postgres(p) => {
                let $exec = &p.pool;
                $body
            }
        }
    };
}

impl CurrencyRepo for SqlCurrencyRepo {
    async fn open_balance_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        starting: i64,
    ) -> Result<bool, DbError> {
        Ok(in_tx!(tx, |c| sqlx::query(sql::OPEN_BALANCE)
            .bind(user_id)
            .bind(starting)
            .execute(c)
            .await?
            .rows_affected())
            == 1)
    }

    async fn balance_in(&self, tx: &mut Tx, user_id: &str) -> Result<Option<i64>, DbError> {
        Ok(in_tx!(tx, |c| sqlx::query_scalar(sql::BALANCE)
            .bind(user_id)
            .fetch_optional(c)
            .await?))
    }

    async fn balance(&self, user_id: &str) -> Result<Option<i64>, DbError> {
        Ok(on_db!(&self.db, |e| sqlx::query_scalar(sql::BALANCE)
            .bind(user_id)
            .fetch_optional(e)
            .await?))
    }

    async fn debit_in(&self, tx: &mut Tx, user_id: &str, amount: i64) -> Result<bool, DbError> {
        Ok(in_tx!(tx, |c| sqlx::query(sql::DEBIT)
            .bind(user_id)
            .bind(amount)
            .execute(c)
            .await?
            .rows_affected())
            == 1)
    }

    async fn credit_in(&self, tx: &mut Tx, user_id: &str, amount: i64) -> Result<bool, DbError> {
        let Some(ceiling) = i64::MAX.checked_sub(amount) else {
            return Ok(false);
        };
        Ok(in_tx!(tx, |c| sqlx::query(sql::CREDIT)
            .bind(user_id)
            .bind(amount)
            .bind(ceiling)
            .execute(c)
            .await?
            .rows_affected())
            == 1)
    }

    async fn insert_in(&self, tx: &mut Tx, row: &TransactionRow) -> Result<bool, DbError> {
        Ok(in_tx!(tx, |c| sqlx::query(sql::INSERT)
            .bind(&row.id)
            .bind(&row.at)
            .bind(&row.user_id)
            .bind(&row.kind)
            .bind(&row.entity_type)
            .bind(&row.entity_id)
            .bind(row.amount)
            .bind(&row.refund_of)
            .bind(&row.actor_id)
            .bind(&row.note)
            .execute(c)
            .await?
            .rows_affected())
            == 1)
    }

    async fn open_charge_in(
        &self,
        tx: &mut Tx,
        entity_type: &str,
        entity_id: &str,
    ) -> Result<Option<TransactionRow>, DbError> {
        Ok(in_tx!(tx, |c| sqlx::query_as(sql::OPEN_CHARGE)
            .bind(entity_type)
            .bind(entity_id)
            .fetch_optional(c)
            .await?))
    }

    async fn list(
        &self,
        user_id: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TransactionRow>, DbError> {
        Ok(on_db!(&self.db, |e| sqlx::query_as(sql::LIST)
            .bind(user_id)
            .bind(limit)
            .bind(offset)
            .fetch_all(e)
            .await?))
    }

    async fn count(&self, user_id: &str) -> Result<i64, DbError> {
        Ok(on_db!(&self.db, |e| sqlx::query_scalar(sql::COUNT)
            .bind(user_id)
            .fetch_one(e)
            .await?))
    }

    async fn ledger_sum(&self, user_id: &str) -> Result<Option<i64>, DbError> {
        Ok(on_db!(&self.db, |e| sqlx::query_scalar(sql::SUM)
            .bind(user_id)
            .fetch_one(e)
            .await?))
    }

    async fn game_cost_in(&self, tx: &mut Tx, game_id: &str) -> Result<Option<i64>, DbError> {
        Ok(in_tx!(tx, |c| sqlx::query_scalar(sql::GAME_COST)
            .bind(game_id)
            .fetch_optional(c)
            .await?))
    }

    async fn game_cost(&self, game_id: &str) -> Result<Option<i64>, DbError> {
        Ok(on_db!(&self.db, |e| sqlx::query_scalar(sql::GAME_COST)
            .bind(game_id)
            .fetch_optional(e)
            .await?))
    }

    async fn set_game_cost_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        cost: i64,
        at: &str,
    ) -> Result<bool, DbError> {
        Ok(in_tx!(tx, |c| sqlx::query(sql::SET_GAME_COST)
            .bind(game_id)
            .bind(cost)
            .bind(at)
            .execute(c)
            .await?
            .rows_affected())
            == 1)
    }
}
