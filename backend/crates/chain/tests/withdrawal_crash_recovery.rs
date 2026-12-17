//! Crash-recovery coverage for the withdrawal worker.
//!
//! Requires `DATABASE_URL` pointing at a database with all migrations applied.
//! Run with:
//! `DATABASE_URL=postgres://... cargo test -p engipay-chain --test withdrawal_crash_recovery -- --ignored`

#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use engipay_chain::workers::withdrawal::{
    DispatchOutcome, FaultInjection, FaultInjectionPoint, PendingWithdrawal, SendFuture,
    WithdrawalSender, WithdrawalWorker,
};
use engipay_core::Chain;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

#[derive(Clone)]
struct RecordingSender {
    sent: Arc<Mutex<Vec<Uuid>>>,
}

impl RecordingSender {
    fn new() -> Self {
        Self {
            sent: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn sent(&self) -> Vec<Uuid> {
        self.sent.lock().unwrap().clone()
    }
}

impl WithdrawalSender for RecordingSender {
    fn chain(&self) -> Chain {
        Chain::Stellar
    }

    fn send<'a>(&'a self, withdrawal: &'a PendingWithdrawal) -> SendFuture<'a> {
        self.sent.lock().unwrap().push(withdrawal.id);
        Box::pin(async {
            DispatchOutcome::Accepted {
                tx_hash: "mock-withdrawal-hash".to_owned(),
            }
        })
    }
}

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    PgPoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await
        .unwrap()
}

async fn seed_pending_withdrawal(pool: &sqlx::PgPool) -> Uuid {
    let user_id = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id) VALUES ($1)")
        .bind(user_id)
        .execute(pool)
        .await
        .unwrap();

    let withdrawal_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO withdrawals
             (id, user_id, chain, asset, amount, estimated_network_fee, destination, status)
         VALUES ($1, $2, 'stellar', 'XLM', 10000000, 100, $3, 'pending_broadcast')",
    )
    .bind(withdrawal_id)
    .bind(user_id)
    .bind(format!("destination-{withdrawal_id}"))
    .execute(pool)
    .await
    .unwrap();
    withdrawal_id
}

async fn status(pool: &sqlx::PgPool, id: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, tx_hash FROM withdrawals WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn every_withdrawal_crash_point_is_safe_across_restart() {
    let pool = pool().await;

    for point in [
        FaultInjectionPoint::BeforeClaim,
        FaultInjectionPoint::AfterClaim,
        FaultInjectionPoint::AfterDispatch,
        FaultInjectionPoint::AfterRecord,
    ] {
        let id = seed_pending_withdrawal(&pool).await;
        let sender = RecordingSender::new();
        let crashing_worker = WithdrawalWorker::new(pool.clone())
            .with_sender(Arc::new(sender.clone()))
            .with_fault_injection(FaultInjection::enable(true).with_point(point));

        // This worker represents the crashed process. The injection is
        // one-shot, so the replacement worker runs with normal behavior.
        crashing_worker.tick().await.unwrap();
        drop(crashing_worker);

        let after_crash = status(&pool, id).await;
        let restarted_worker =
            WithdrawalWorker::new(pool.clone()).with_sender(Arc::new(sender.clone()));
        restarted_worker.tick().await.unwrap();
        let after_restart = status(&pool, id).await;
        let sent = sender.sent();

        match point {
            FaultInjectionPoint::BeforeClaim => {
                assert_eq!(after_crash.0, "pending_broadcast");
                assert!(after_crash.1.is_none());
                assert_eq!(sent, vec![id]);
                assert_eq!(after_restart.0, "broadcast_accepted");
                assert_eq!(after_restart.1.as_deref(), Some("mock-withdrawal-hash"));
            }
            FaultInjectionPoint::AfterClaim => {
                // A claimed row is deliberately not retried automatically:
                // the sender may have been reached before a real process died.
                assert_eq!(after_crash.0, "broadcasting");
                assert!(sent.is_empty());
                assert_eq!(after_restart.0, "broadcasting");
            }
            FaultInjectionPoint::AfterDispatch => {
                assert_eq!(after_crash.0, "broadcasting");
                assert_eq!(sent, vec![id]);
                assert_eq!(after_restart.0, "broadcasting");
                assert_eq!(sender.sent(), vec![id]);
            }
            FaultInjectionPoint::AfterRecord => {
                assert_eq!(after_crash.0, "broadcast_accepted");
                assert_eq!(after_crash.1.as_deref(), Some("mock-withdrawal-hash"));
                assert_eq!(sent, vec![id]);
                assert_eq!(after_restart, after_crash);
            }
        }
    }
}
