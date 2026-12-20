//! `CurrencyRepo` conformance on every available backend: conditional balance updates, the
//! refund-once rule and the database range checks.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::currency::{
    CurrencyRepo, KIND_CREATE, KIND_DELETE_REFUND, SqlCurrencyRepo, TransactionRow,
};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, DbError, new_id};
use harness::with_each_backend;

const T0: &str = "2026-01-01T00:00:00.000Z";

async fn user(db: &Db) -> String {
    let id = new_id();
    let row = UserRow {
        id: id.clone(),
        username: format!("cur-{}", &id[24..]),
        email: Some(format!("cur-{}@example.com", &id[24..])),
        email_verified_at: None,
        display_name: "Currency".into(),
        kind: UserKind::User,
        disabled: false,
        password_hash: Some("$argon2id$v=19$placeholder".to_owned()),
        created_at: T0.to_owned(),
        updated_at: T0.to_owned(),
    };
    let repo = SqlUserRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
        .await
        .expect("user");
    id
}

fn row(user: &str, kind: &str, amount: i64, refund_of: Option<String>) -> TransactionRow {
    TransactionRow {
        id: new_id(),
        at: T0.to_owned(),
        user_id: user.to_owned(),
        kind: kind.to_owned(),
        entity_type: "server".into(),
        entity_id: "s1".into(),
        amount,
        refund_of,
        actor_id: None,
        note: String::new(),
    }
}

#[tokio::test]
async fn balances_move_only_by_conditional_updates() {
    with_each_backend(|db, _| async move {
        let owner = user(&db).await;
        let repo = SqlCurrencyRepo::new(db.clone());
        let (r, u) = (repo.clone(), owner.clone());
        db.tx(move |tx| {
            Box::pin(async move {
                assert!(!r.debit_in(tx, &u, 1).await?, "no balance row yet");
                assert!(r.open_balance_in(tx, &u, 3).await?);
                assert!(!r.open_balance_in(tx, &u, 9).await?, "the first start wins");
                assert!(r.debit_in(tx, &u, 3).await?);
                assert!(!r.debit_in(tx, &u, 1).await?, "never below zero");
                assert!(r.credit_in(tx, &u, 4).await?);
                assert_eq!(r.balance_in(tx, &u).await?, Some(4));
                assert!(r.credit_in(tx, &u, i64::MAX - 4).await?);
                assert!(
                    !r.credit_in(tx, &u, 1).await?,
                    "no wrap past the largest balance"
                );
                assert!(!r.credit_in(tx, &u, i64::MIN).await?);
                assert_eq!(r.balance_in(tx, &u).await?, Some(i64::MAX));
                Ok(())
            })
        })
        .await
        .expect("tx");
        assert_eq!(repo.balance(&owner).await.expect("read"), Some(i64::MAX));
    })
    .await;
}

#[tokio::test]
async fn a_charge_is_refunded_once_and_ranges_are_checked() {
    with_each_backend(|db, _| async move {
        let owner = user(&db).await;
        let repo = SqlCurrencyRepo::new(db.clone());
        let (r, u) = (repo.clone(), owner.clone());
        db.tx(move |tx| {
            Box::pin(async move {
                r.open_balance_in(tx, &u, 3).await?;
                let charge = row(&u, KIND_CREATE, -2, None);
                assert!(r.insert_in(tx, &charge).await?);
                let open = r.open_charge_in(tx, "server", "s1").await?;
                assert_eq!(open.map(|c| c.id), Some(charge.id.clone()));
                let refund = row(&u, KIND_DELETE_REFUND, 2, Some(charge.id.clone()));
                assert!(r.insert_in(tx, &refund).await?);
                let again = row(&u, KIND_DELETE_REFUND, 2, Some(charge.id));
                assert!(
                    !r.insert_in(tx, &again).await?,
                    "the charge was refunded already"
                );
                assert_eq!(r.open_charge_in(tx, "server", "s1").await?, None);
                Ok(())
            })
        })
        .await
        .expect("tx");
        assert_eq!(repo.count(&owner).await.expect("count"), 2);
        assert_eq!(repo.ledger_sum(&owner).await.expect("sum"), Some(0));

        let (r, u) = (repo.clone(), owner.clone());
        for amount in [0, 1_000_001, -1_000_001] {
            let (r, u) = (r.clone(), u.clone());
            let result = db
                .tx(move |tx| {
                    Box::pin(
                        async move { r.insert_in(tx, &row(&u, KIND_CREATE, amount, None)).await },
                    )
                })
                .await;
            assert!(
                matches!(result, Err(DbError::Conflict)),
                "{amount}: {result:?}"
            );
        }
        assert_eq!(repo.game_cost("missing").await.expect("cost"), None);
    })
    .await;
}
