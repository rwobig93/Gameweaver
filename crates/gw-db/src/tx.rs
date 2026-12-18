//! Transactions spanning several repositories.

use std::future::Future;
use std::pin::Pin;

use sqlx::{PgConnection, Postgres, SqliteConnection, Transaction};

use crate::error::DbError;

/// Boxed future returned by a closure passed to [`crate::Db::tx`].
pub type TxFuture<'t, T> = Pin<Box<dyn Future<Output = Result<T, DbError>> + Send + 't>>;

/// An open transaction on either backend.
///
/// Repositories expose `*_in(&mut Tx, ...)` variants that run on the caller's
/// transaction; nested calls simply pass the same `Tx` along, so there are no savepoints.
#[derive(Debug)]
pub struct Tx {
    pub(crate) inner: TxInner,
}

#[derive(Debug)]
pub(crate) enum TxInner {
    Sqlite(Transaction<'static, sqlx::Sqlite>),
    Postgres(Transaction<'static, Postgres>),
}

/// Borrowed connection of an open [`Tx`], for backend-specific SQL.
#[derive(Debug)]
pub enum TxConn<'a> {
    /// SQLite writer connection.
    Sqlite(&'a mut SqliteConnection),
    /// PostgreSQL connection.
    Postgres(&'a mut PgConnection),
}

impl Tx {
    /// Borrow the underlying connection to execute statements inside the transaction.
    pub fn conn(&mut self) -> TxConn<'_> {
        match &mut self.inner {
            TxInner::Sqlite(tx) => TxConn::Sqlite(tx),
            TxInner::Postgres(tx) => TxConn::Postgres(tx),
        }
    }

    pub(crate) async fn commit(self) -> Result<(), DbError> {
        match self.inner {
            TxInner::Sqlite(tx) => tx.commit().await?,
            TxInner::Postgres(tx) => tx.commit().await?,
        }
        Ok(())
    }

    pub(crate) async fn rollback(self) {
        let result = match self.inner {
            TxInner::Sqlite(tx) => tx.rollback().await,
            TxInner::Postgres(tx) => tx.rollback().await,
        };
        if let Err(error) = result {
            tracing::warn!(%error, "transaction rollback failed");
        }
    }
}
