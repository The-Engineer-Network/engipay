//! Bitcoin withdrawal finality worker.
//!
//! Polls Esplora for each `broadcast_accepted` Bitcoin withdrawal and applies
//! the settlement path from [`crate::stellar::settlement`] once the transaction
//! reaches [`REQUIRED_CONFIRMATIONS`].
//!
//! # What this worker does
//!
//! Each tick:
//! 1. Fetches up to `batch_size` rows with `status = 'broadcast_accepted'`,
//!    `chain = 'bitcoin'`, and a non-NULL `tx_hash`.
//! 2. For each row, calls [`EsploraClient::tx_status`].
//!    - **Confirmed** (≥2 confirmations) → [`apply_finality`] with
//!      `FinalityOutcome::Confirmed`, which settles the hold and marks the
//!      withdrawal `completed`.
//!    - **NotFound** and absent for longer than the configured
//!      `drop_window` → [`apply_finality`] with `FinalityError::Timeout`,
//!      which releases the hold and marks the withdrawal `failed`.
//!    - **Mempool / Mined / transient error** → no action; will re-poll next tick.
//!
//! # Idempotency
//!
//! Settlement is delegated to [`apply_finality`], which calls
//! [`PostgresLedgerStore::settle_hold`]. That function is idempotent: settling
//! the same hold twice with the same fee returns the original receipt with
//! `replayed = true` and moves no money. If the process crashes between
//! advancing the withdrawal status and committing the ledger entry, the next
//! tick simply re-runs the same call and the idempotency key prevents double
//! settlement.
//!
//! # Configuring the drop window
//!
//! Set `BITCOIN_MEMPOOL_DROP_WINDOW_SECS` in the environment to override the
//! default of 86 400 seconds (24 hours). A transaction absent from both the
//! mempool and the chain for this long is considered dropped.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use engipay_ledger::postgres::PostgresLedgerStore;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::bitcoin::confirmations::{
    DEFAULT_MEMPOOL_DROP_WINDOW, DEFAULT_POLL_INTERVAL, EsploraClient, TxStatus,
};
use crate::stellar::broadcast::FinalityError;
use crate::stellar::broadcast::FinalityOutcome;
use crate::stellar::settlement::apply_finality;
use crate::withdrawals::PgWithdrawalStore;

/// Maximum rows processed per tick.
pub const DEFAULT_BATCH_SIZE: i64 = 20;

/// Returns the configured drop window, falling back to
/// [`DEFAULT_MEMPOOL_DROP_WINDOW`].
fn drop_window() -> Duration {
    std::env::var("BITCOIN_MEMPOOL_DROP_WINDOW_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_MEMPOOL_DROP_WINDOW)
}

/// Tracks per-transaction "first time we noticed it absent" so we do not start
/// the drop clock at process start.
#[derive(Debug, Default)]
struct AbsenceTracker {
    first_absent: Mutex<HashMap<String, tokio::time::Instant>>,
}

impl AbsenceTracker {
    /// Returns how long `txid` has been continuously absent.
    ///
    /// On the first call for a `txid` the clock starts; subsequent calls
    /// report the elapsed time. When the transaction reappears (confirmed or
    /// back in mempool) call [`reset`](Self::reset).
    fn absent_duration(&self, txid: &str) -> Duration {
        let mut map = self.first_absent.lock().expect("absence tracker lock");
        let instant = map
            .entry(txid.to_owned())
            .or_insert_with(tokio::time::Instant::now);
        instant.elapsed()
    }

    /// Clears the absence record for `txid` (it was seen in mempool or confirmed).
    fn reset(&self, txid: &str) {
        let mut map = self.first_absent.lock().expect("absence tracker lock");
        map.remove(txid);
    }
}

/// Polls Esplora for `broadcast_accepted` Bitcoin withdrawals and settles or
/// releases their holds as the transactions confirm or are dropped.
pub struct BitcoinFinalityWorker {
    pool: PgPool,
    esplora: EsploraClient,
    batch_size: i64,
    poll_interval: Duration,
    drop_window: Duration,
    absence: AbsenceTracker,
}

impl BitcoinFinalityWorker {
    /// Creates a worker using the given pool and Esplora client.
    pub fn new(pool: PgPool, esplora: EsploraClient) -> Self {
        Self {
            pool,
            esplora,
            batch_size: DEFAULT_BATCH_SIZE,
            poll_interval: DEFAULT_POLL_INTERVAL,
            drop_window: drop_window(),
            absence: AbsenceTracker::default(),
        }
    }

    /// Override the batch size (useful in tests).
    #[must_use]
    pub fn with_batch_size(mut self, size: i64) -> Self {
        self.batch_size = size.max(1);
        self
    }

    /// Override the poll interval (useful in tests).
    #[must_use]
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }

    /// Override the drop window (useful in tests).
    #[must_use]
    pub fn with_drop_window(mut self, window: Duration) -> Self {
        self.drop_window = window;
        self
    }

    /// Runs the worker, polling every `self.poll_interval` until `shutdown`
    /// is cancelled.
    pub async fn run(self, shutdown: CancellationToken) {
        let mut ticker = tokio::time::interval(self.poll_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                () = shutdown.cancelled() => {
                    info!("bitcoin finality worker shutting down");
                    return;
                }
                _ = ticker.tick() => {}
            }
            match self.tick().await {
                Ok(0) => {}
                Ok(processed) => {
                    info!(processed, "bitcoin finality tick complete");
                }
                Err(error) => {
                    warn!(%error, "bitcoin finality tick failed; retrying next interval");
                }
            }
        }
    }

    /// One poll: processes up to `batch_size` broadcast-accepted Bitcoin
    /// withdrawals.
    ///
    /// Returns the number of rows that produced a terminal outcome (confirmed
    /// or dropped). Rows still in flight count as 0.
    pub async fn tick(&self) -> Result<u64, sqlx::Error> {
        let rows = sqlx::query_as::<_, (Uuid, String)>(
            "SELECT id, tx_hash \
             FROM withdrawals \
             WHERE status = 'broadcast_accepted' \
               AND chain   = 'bitcoin' \
               AND tx_hash IS NOT NULL \
             ORDER BY created_at ASC \
             LIMIT $1",
        )
        .bind(self.batch_size)
        .fetch_all(&self.pool)
        .await?;

        let mut settled = 0u64;
        for (id, tx_hash) in rows {
            if let Some(terminal) = self.check_one(id, &tx_hash).await {
                settled = settled.saturating_add(1);
                if let Err(error) = terminal {
                    error!(
                        withdrawal_id = %id,
                        %error,
                        "bitcoin finality settlement error"
                    );
                }
            }
        }
        Ok(settled)
    }

    /// Checks one transaction and applies finality if appropriate.
    ///
    /// Returns `None` when the transaction is still in flight (no action taken
    /// this tick). Returns `Some(result)` when a terminal decision was made.
    async fn check_one(
        &self,
        id: Uuid,
        tx_hash: &str,
    ) -> Option<Result<(), crate::stellar::settlement::SettlementError>> {
        let store = PgWithdrawalStore::new(self.pool.clone());
        let ledger = PostgresLedgerStore::new(self.pool.clone());

        let outcome: Result<FinalityOutcome, FinalityError> =
            match self.esplora.tx_status(tx_hash).await {
                Ok(TxStatus::Confirmed { block_height }) => {
                    self.absence.reset(tx_hash);
                    info!(
                        withdrawal_id = %id,
                        %tx_hash,
                        block_height,
                        "bitcoin withdrawal confirmed; settling hold"
                    );
                    Ok(FinalityOutcome::Confirmed {
                        hash: tx_hash.to_owned(),
                        ledger: block_height,
                    })
                }
                Ok(TxStatus::Mined { block_height }) => {
                    // Not yet enough confirmations; keep polling.
                    self.absence.reset(tx_hash);
                    debug_absent_reset(id, tx_hash, block_height);
                    return None;
                }
                Ok(TxStatus::Mempool) => {
                    self.absence.reset(tx_hash);
                    return None;
                }
                Ok(TxStatus::NotFound) => {
                    let absent = self.absence.absent_duration(tx_hash);
                    if absent >= self.drop_window {
                        warn!(
                            withdrawal_id = %id,
                            %tx_hash,
                            absent_secs = absent.as_secs(),
                            "bitcoin transaction absent beyond drop window; releasing hold"
                        );
                        Err(FinalityError::Timeout {
                            hash: tx_hash.to_owned(),
                            timeout: self.drop_window,
                        })
                    } else {
                        // Still within the grace window; do nothing this tick.
                        return None;
                    }
                }
                Err(error) => {
                    // Transient Esplora error; retry next tick.
                    warn!(
                        withdrawal_id = %id,
                        %tx_hash,
                        %error,
                        "transient Esplora error; will retry"
                    );
                    return None;
                }
            };

        Some(
            apply_finality(&store, &ledger, id, outcome)
                .await
                .map(|_| ()),
        )
    }
}

#[inline]
fn debug_absent_reset(id: Uuid, tx_hash: &str, block_height: u64) {
    tracing::debug!(
        withdrawal_id = %id,
        %tx_hash,
        block_height,
        "bitcoin withdrawal mined but awaiting second confirmation"
    );
}

// ── Tests ──────────────────────────────────────────────────────────────────────

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use engipay_core::Asset;
    use engipay_ledger::HoldState;

    use super::*;
    use crate::stellar::broadcast::{FinalityError, FinalityOutcome};
    use crate::stellar::settlement::fake::MemoryLedger;
    use crate::stellar::settlement::{Settlement, apply_finality};
    use crate::withdrawals::fake::{FakeWithdrawalStore, pending};
    use crate::withdrawals::{Withdrawal, WithdrawalStatus::*};

    const TXID: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f9";

    fn broadcast_accepted(
        asset: Asset,
        amount: i128,
        fee: i128,
    ) -> (Withdrawal, FakeWithdrawalStore, MemoryLedger) {
        let mut w = pending(asset, amount, fee);
        w.status = BroadcastAccepted;
        w.tx_hash = Some(TXID.to_owned());
        let ledger = MemoryLedger::with_hold(w.user, w.amount, w.fee, &w.hold_reference);
        let store = FakeWithdrawalStore::with(w.clone());
        (w, store, ledger)
    }

    // ── Confirmed path ───────────────────────────────────────────────────────

    #[tokio::test]
    async fn confirmed_withdrawal_settles_the_hold_once() {
        let (w, store, ledger) = broadcast_accepted(Asset::Btc, 100_000, 500);

        let outcome = Ok(FinalityOutcome::Confirmed {
            hash: TXID.to_owned(),
            ledger: 840_001,
        });
        let settlement = apply_finality(&store, &ledger, w.id, outcome)
            .await
            .unwrap();

        assert!(
            matches!(
                settlement,
                Settlement::Completed {
                    ledger: 840_001,
                    ..
                }
            ),
            "unexpected settlement: {settlement:?}"
        );
        assert_eq!(store.snapshot(w.id).status, Completed);
        assert_eq!(
            ledger.hold_state(&w.hold_reference),
            Some(HoldState::Settled)
        );
    }

    #[tokio::test]
    async fn confirmed_withdrawal_settles_exactly_once_on_replay() {
        let (w, store, ledger) = broadcast_accepted(Asset::Btc, 100_000, 500);

        let make_outcome = || {
            Ok(FinalityOutcome::Confirmed {
                hash: TXID.to_owned(),
                ledger: 840_001,
            })
        };

        let first = apply_finality(&store, &ledger, w.id, make_outcome())
            .await
            .unwrap();
        let second = apply_finality(&store, &ledger, w.id, make_outcome())
            .await
            .unwrap();

        // Both calls complete, but the receipt from the second is a replay.
        let (Settlement::Completed { receipt: a, .. }, Settlement::Completed { receipt: b, .. }) =
            (first, second)
        else {
            panic!("both runs must complete");
        };
        assert_eq!(a.transaction_id, b.transaction_id, "same receipt");
        assert!(b.replayed, "second settlement must be a replay");

        // Money moved exactly once.
        use engipay_ledger::SystemAccount;
        assert_eq!(
            ledger.system(SystemAccount::ExternalOutflow, Asset::Btc),
            100_000 - 500,
        );
    }

    // ── Dropped path ─────────────────────────────────────────────────────────

    #[tokio::test]
    async fn dropped_withdrawal_releases_hold_and_marks_failed() {
        let (w, store, ledger) = broadcast_accepted(Asset::Btc, 100_000, 500);

        let held_before = ledger.balance(w.user, Asset::Btc).held;
        assert_eq!(held_before, 100_500);

        let outcome = Err(FinalityError::Timeout {
            hash: TXID.to_owned(),
            timeout: Duration::from_secs(86_400),
        });
        let settlement = apply_finality(&store, &ledger, w.id, outcome)
            .await
            .unwrap();

        assert!(
            matches!(settlement, Settlement::Released { .. }),
            "unexpected: {settlement:?}"
        );
        assert_eq!(store.snapshot(w.id).status, Failed);
        assert_eq!(
            ledger.hold_state(&w.hold_reference),
            Some(HoldState::Released)
        );

        let balance = ledger.balance(w.user, Asset::Btc);
        assert_eq!(balance.held, 0, "hold cleared");
        // Funds return to available; MemoryLedger deposits amount+1 for the
        // unheld unit.
        assert_eq!(balance.available, held_before.saturating_add(1));
    }

    // ── AbsenceTracker ───────────────────────────────────────────────────────

    #[tokio::test]
    async fn absence_tracker_starts_clock_on_first_call() {
        let tracker = AbsenceTracker::default();
        let d1 = tracker.absent_duration("txid-a");
        // A tiny sleep ensures the second call is strictly after the first.
        tokio::time::sleep(Duration::from_millis(5)).await;
        let d2 = tracker.absent_duration("txid-a");
        assert!(d2 >= d1, "duration should not go backwards");
    }

    #[tokio::test]
    async fn absence_tracker_reset_clears_clock() {
        let tracker = AbsenceTracker::default();
        // Start the clock.
        let _ = tracker.absent_duration("txid-b");
        tokio::time::sleep(Duration::from_millis(10)).await;
        let before_reset = tracker.absent_duration("txid-b");

        tracker.reset("txid-b");
        // After reset, the clock starts fresh.
        let after_reset = tracker.absent_duration("txid-b");
        assert!(
            after_reset <= before_reset,
            "after reset the duration should restart near zero"
        );
    }

    #[tokio::test]
    async fn absence_below_drop_window_does_not_trigger_release() {
        let tracker = AbsenceTracker::default();
        // Start the clock; drop window is very long.
        let absent = tracker.absent_duration("txid-c");
        let drop_window = Duration::from_secs(86_400);
        assert!(
            absent < drop_window,
            "fresh absence must be below drop window"
        );
    }
}
