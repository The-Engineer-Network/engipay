//! Asynchronous polling loop for Stellar Horizon deposits.
//!
//! [`StellarWatcher`] wraps the existing [`StellarClient`] and runs a resilient
//! Tokio interval timer that continuously queries Horizon for new closed ledgers
//! and payment operations directed at the custody account.
//!
//! # Design
//!
//! - Reuses [`StellarClient`] — no second Horizon client.
//! - Polls on a configurable interval (default 3 s, well inside Stellar's ~5 s
//!   ledger close time, so no ledger is missed under normal conditions).
//! - Overlaps by one ledger on purpose: the cursor is set to the *last seen
//!   tip* before fetching, so a deposit that arrived exactly at the previous
//!   tip is never silently skipped.  The in-memory `seen` set deduplicates the
//!   overlap.
//! - Errors from Horizon are logged as warnings and retried on the next tick;
//!   they never crash the loop.
//! - The watcher stops cleanly when the [`tokio::CancellationToken`] is
//!   cancelled (or a `ctrl_c` signal arrives if callers prefer that).
//!
//! # Moving from main.rs
//!
//! The original ad-hoc `watch()` loop in `main.rs` is superseded by this type.
//! `main.rs` should be updated to construct a [`StellarWatcher`] and call
//! [`StellarWatcher::run`].

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::stellar::StellarClient;
use crate::stellar::payment::{RefundRequest, StellarSigner};
use crate::{ChainClient, ObservedDeposit, UnsupportedIncomingPayment, is_creditable};

/// Maximum references held in the deduplication ring-buffer.
const SEEN_CAPACITY: usize = 10_000;

/// Default poll interval — slightly below Stellar's ~5 s ledger close time so
/// no ledger is missed under normal network conditions.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(3);

// ── Watcher ───────────────────────────────────────────────────────────────────

/// Polls Stellar Horizon for new deposits into the custody account.
///
/// Construct with [`StellarWatcher::new`] and start with [`StellarWatcher::run`].
pub struct StellarWatcher {
    client: StellarClient,
    poll_interval: Duration,
}

impl StellarWatcher {
    /// Creates a new watcher backed by `client`.
    ///
    /// `poll_interval` controls how often Horizon is queried.  Use
    /// [`DEFAULT_POLL_INTERVAL`] if you do not have a specific requirement.
    pub fn new(client: StellarClient, poll_interval: Duration) -> Self {
        Self {
            client,
            poll_interval,
        }
    }

    /// Runs the polling loop until `cancel` is cancelled.
    ///
    /// `start_ledger` is the first ledger to check.  Callers typically pass
    /// the value of `STELLAR_START_LEDGER` from the environment, or the
    /// current tip when none is configured.
    ///
    /// The loop:
    /// 1. Waits for the next interval tick (or returns immediately on the
    ///    first call so startup is fast).
    /// 2. Fetches the current Horizon tip.
    /// 3. Fetches all payments from `next_ledger` onwards.
    /// 4. For each creditable, unseen deposit, calls `on_deposit`.
    /// 5. Advances the cursor to the fetched tip (overlap-by-one is the
    ///    reason we use the *previous* `next_ledger` in step 3).
    ///
    /// `on_deposit` receives every new creditable deposit.  Errors it returns
    /// are surfaced to the caller as the `Err` variant of the run result so
    /// the supervisor can decide whether to restart.
    pub async fn run<F, Fut>(&self, start_ledger: u64, cancel: CancellationToken, mut on_deposit: F)
    where
        F: FnMut(ObservedDeposit) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        let mut next_ledger = start_ledger;
        let mut seen: HashSet<String> = HashSet::new();
        let mut seen_order: VecDeque<String> = VecDeque::new();
        let mut ticker = tokio::time::interval(self.poll_interval);
        // The first tick fires immediately; subsequent ticks wait `poll_interval`.
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        info!(
            network    = ?self.client.config().network,
            custody    = %self.client.config().custody_account,
            from_ledger = next_ledger,
            interval_ms = self.poll_interval.as_millis(),
            "StellarWatcher starting"
        );

        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    info!("StellarWatcher cancelled; stopping");
                    return;
                }
                _ = ticker.tick() => {}
            }

            // Fetch the tip first so we know how many confirmations each
            // deposit has. An error here just delays the tick; the cursor
            // does not move.
            let tip = match self.client.latest_height().await {
                Ok(tip) => tip,
                Err(error) => {
                    warn!(%error, "Horizon unavailable; retrying on next tick");
                    continue;
                }
            };

            let deposits = match self.client.deposits_since(next_ledger).await {
                Ok(deposits) => deposits,
                Err(error) => {
                    warn!(%error, "could not read Stellar deposits; retrying on next tick");
                    continue;
                }
            };

            for deposit in deposits {
                if !is_creditable(&self.client, &deposit) {
                    continue;
                }
                if seen.contains(&deposit.reference) {
                    continue;
                }

                // Persist reference before calling the callback so a panic in
                // the callback does not cause the deposit to be processed again.
                seen.insert(deposit.reference.clone());
                seen_order.push_back(deposit.reference.clone());
                while seen_order.len() > SEEN_CAPACITY {
                    if let Some(oldest) = seen_order.pop_front() {
                        seen.remove(&oldest);
                    }
                }

                on_deposit(deposit).await;
            }

            // Record lag metrics: how far behind the watcher cursor is.
            {
                use std::sync::atomic::Ordering;
                crate::metrics::LATEST_HORIZON_LEDGER.store(tip, Ordering::Relaxed);
                let lag = tip.saturating_sub(next_ledger);
                crate::metrics::WATCHER_LAG_LEDGERS.store(lag, Ordering::Relaxed);
                crate::metrics::LAST_PROCESSED_LEDGER.store(next_ledger, Ordering::Relaxed);
            }

            // Advance the cursor to the tip.  Overlap-by-one: the *next* call
            // to `deposits_since(next_ledger)` will re-fetch from here, so any
            // deposit that arrived in this exact ledger but was not yet
            // confirmed is naturally retried.
            next_ledger = tip;
        }
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

// ── Unsupported incoming payments ─────────────────────────────────────────────

/// Below this many stroops an unsupported incoming payment is not worth the
/// XLM fee a refund transaction costs, so it is flagged for an operator
/// instead of being sent back. 200_000 stroops is 0.02 XLM.
pub const REFUND_DUST_THRESHOLD_STROOPS: i64 = 200_000;

/// What to do with one unsupported incoming payment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnsupportedPlan {
    /// Send the received asset back to the sender.
    Refund(RefundRequest),
    /// Leave it recorded in `unsupported_deposits` for an operator, with the
    /// given stable reason stored on the row.
    Flag(&'static str),
}

/// Decides whether an unsupported incoming payment is refunded or flagged.
///
/// A refund is only automatic when the payment names a sender, carries a
/// positive amount, the sender holds a trustline for the exact asset (checked
/// by the caller against Horizon), and the amount clears the dust threshold.
/// Every other case stays recorded and flagged; nothing is ever credited.
pub fn plan_unsupported_refund(
    payment: &UnsupportedIncomingPayment,
    sender_has_trustline: bool,
) -> UnsupportedPlan {
    if payment.sender.is_empty() || payment.amount_stroops <= 0 {
        return UnsupportedPlan::Flag("missing_sender_or_amount");
    }
    if !sender_has_trustline {
        return UnsupportedPlan::Flag("no_trustline");
    }
    if payment.amount_stroops < REFUND_DUST_THRESHOLD_STROOPS {
        return UnsupportedPlan::Flag("below_dust_threshold");
    }
    UnsupportedPlan::Refund(RefundRequest {
        destination: payment.sender.clone(),
        asset_code: payment.asset_code.clone(),
        asset_issuer: payment.asset_issuer.clone(),
        amount_stroops: payment.amount_stroops,
    })
}

/// Records unsupported incoming payments and refunds them when possible.
///
/// Each payment is inserted into the `unsupported_deposits` table exactly once
/// (the reference column is unique), so watcher overlap and restarts cannot
/// double-record or double-refund. The row is then refunded or flagged:
///
/// * refunded: the sender holds a trustline for the asset, the amount clears
///   [`REFUND_DUST_THRESHOLD_STROOPS`], and a custody signer is configured;
/// * flagged: anything else, including a missing trustline, a dust amount, a
///   missing signer, or a Horizon failure while sending the refund.
///
/// Unsupported payments are never credited to a user balance.
pub struct UnsupportedDepositRefunder {
    client: StellarClient,
    signer: Option<Arc<dyn StellarSigner>>,
    pool: sqlx::PgPool,
}

impl UnsupportedDepositRefunder {
    pub fn new(
        client: StellarClient,
        signer: Option<Arc<dyn StellarSigner>>,
        pool: sqlx::PgPool,
    ) -> Self {
        Self {
            client,
            signer,
            pool,
        }
    }

    /// Records `payment`, then refunds or flags it. Never panics; failures are
    /// logged and leave the row visible to an operator.
    pub async fn handle(&self, payment: UnsupportedIncomingPayment) {
        let inserted = sqlx::query_scalar::<_, i64>(
            r#"
            INSERT INTO unsupported_deposits
                (reference, sender, asset_code, asset_issuer, amount_stroops, counterfeit_usdc)
            VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (reference) DO NOTHING
            RETURNING id
            "#,
        )
        .bind(&payment.reference)
        .bind(&payment.sender)
        .bind(&payment.asset_code)
        .bind(&payment.asset_issuer)
        .bind(payment.amount_stroops)
        .bind(payment.counterfeit_usdc)
        .fetch_optional(&self.pool)
        .await;
        match inserted {
            Ok(Some(_)) => {}
            // Already recorded: a refund or flag must never repeat.
            Ok(None) => return,
            Err(error) => {
                warn!(
                    reference = %payment.reference,
                    %error,
                    "could not record unsupported deposit; it is in the logs only"
                );
                return;
            }
        }

        let trustline = match self
            .client
            .has_trustline(&payment.sender, &payment.asset_code, &payment.asset_issuer)
            .await
        {
            Ok(trustline) => trustline,
            Err(error) => {
                warn!(
                    reference = %payment.reference,
                    %error,
                    "could not read the sender trustline; flagging for an operator"
                );
                self.flag(&payment.reference, "trustline_check_failed").await;
                return;
            }
        };

        match plan_unsupported_refund(&payment, trustline) {
            UnsupportedPlan::Refund(request) => {
                let Some(signer) = self.signer.as_deref() else {
                    self.flag(&payment.reference, "no_signer").await;
                    return;
                };
                match self.client.send_refund(signer, &request).await {
                    Ok(hash) => {
                        let recorded = sqlx::query(
                            r#"
                            UPDATE unsupported_deposits
                            SET status = 'refunded', refund_tx_hash = $2, updated_at = now()
                            WHERE reference = $1
                            "#,
                        )
                        .bind(&payment.reference)
                        .bind(&hash)
                        .execute(&self.pool)
                        .await;
                        match recorded {
                            Ok(_) => info!(
                                reference = %payment.reference,
                                hash = %hash,
                                "unsupported deposit refunded"
                            ),
                            Err(error) => warn!(
                                reference = %payment.reference,
                                %error,
                                "refund landed but the row could not be updated"
                            ),
                        }
                    }
                    Err(error) => {
                        warn!(
                            reference = %payment.reference,
                            %error,
                            "refund could not be sent; flagging for an operator"
                        );
                        self.flag(&payment.reference, "refund_failed").await;
                    }
                }
            }
            UnsupportedPlan::Flag(reason) => self.flag(&payment.reference, reason).await,
        }
    }

    /// Marks the recorded row as flagged with a stable reason.
    async fn flag(&self, reference: &str, reason: &str) {
        let flagged = sqlx::query(
            r#"
            UPDATE unsupported_deposits
            SET status = 'flagged', flag_reason = $2, updated_at = now()
            WHERE reference = $1
            "#,
        )
        .bind(reference)
        .bind(reason)
        .execute(&self.pool)
        .await;
        if let Err(error) = flagged {
            warn!(
                reference = %reference,
                %error,
                "could not flag the unsupported deposit row"
            );
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio_util::sync::CancellationToken;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::stellar::{StellarClient, StellarConfig, StellarNetwork};
    use engipay_core::stellar::muxed_deposit_address;

    use super::*;

    fn g_account(seed: u8) -> String {
        stellar_strkey::ed25519::PublicKey([seed; 32])
            .to_string()
            .as_str()
            .to_owned()
    }

    async fn watcher(server: &MockServer) -> StellarWatcher {
        let custody = g_account(1);
        let config =
            StellarConfig::new(StellarNetwork::Testnet, Some(server.uri()), &custody).unwrap();
        let client = StellarClient::new(config).unwrap();
        StellarWatcher::new(client, Duration::from_millis(50))
    }

    /// Mounts a Horizon `/` root that reports ledger 100 as the tip.
    async fn mount_root(server: &MockServer, tip: u64) {
        Mock::given(method("GET"))
            .and(path("/"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "history_latest_ledger": tip })),
            )
            .mount(server)
            .await;
    }

    /// Mounts an empty payments page for any cursor.
    async fn mount_empty_payments(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path(format!("/accounts/{}/payments", g_account(1))))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "_embedded": { "records": [] }
            })))
            .mount(server)
            .await;
    }

    // ── Test: watcher starts and calls on_deposit for each new deposit ────────

    #[tokio::test]
    async fn watcher_reports_new_creditable_deposits() {
        let server = MockServer::start().await;
        let custody = g_account(1);
        let muxed = muxed_deposit_address(&custody, 7).unwrap();

        mount_root(&server, 100).await;

        Mock::given(method("GET"))
            .and(path(format!("/accounts/{custody}/payments")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "_embedded": { "records": [
                    {
                        "paging_token": "206158434305",
                        "type": "payment",
                        "transaction_hash": "aabbcc",
                        "transaction_successful": true,
                        "to": custody,
                        "to_muxed": muxed,
                        "asset_type": "native",
                        "amount": "5.0000000",
                        "transaction": { "ledger": 99, "successful": true }
                    }
                ]}
            })))
            .mount(&server)
            .await;

        let w = watcher(&server).await;
        let cancel = CancellationToken::new();
        let collected: Arc<Mutex<Vec<ObservedDeposit>>> = Arc::new(Mutex::new(Vec::new()));
        let collected_clone = collected.clone();
        let cancel_clone = cancel.clone();

        // Run the watcher briefly then cancel.
        let handle = tokio::spawn(async move {
            w.run(99, cancel_clone, |deposit| {
                let collected = collected.clone();
                async move {
                    collected.lock().unwrap().push(deposit);
                }
            })
            .await;
        });

        // Give it one full tick then cancel.
        tokio::time::sleep(Duration::from_millis(200)).await;
        cancel.cancel();
        handle.await.unwrap();

        let deposits = collected_clone.lock().unwrap();
        assert_eq!(deposits.len(), 1, "expected one deposit");
        assert_eq!(deposits[0].reference, "stellar:aabbcc:206158434305");
    }

    // ── Test: watcher deduplicates repeats (overlap-by-one) ──────────────────

    #[tokio::test]
    async fn watcher_deduplicates_overlapping_deposits() {
        let server = MockServer::start().await;
        let custody = g_account(1);
        let muxed = muxed_deposit_address(&custody, 3).unwrap();

        // Horizon always returns the same deposit — it should be credited once.
        Mock::given(method("GET"))
            .and(path("/"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "history_latest_ledger": 50u64 })),
            )
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path(format!("/accounts/{custody}/payments")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "_embedded": { "records": [
                    {
                        "paging_token": "111",
                        "type": "payment",
                        "transaction_hash": "deadbeef",
                        "transaction_successful": true,
                        "to": custody,
                        "to_muxed": muxed,
                        "asset_type": "native",
                        "amount": "1.0000000",
                        "transaction": { "ledger": 49, "successful": true }
                    }
                ]}
            })))
            .mount(&server)
            .await;

        let w = watcher(&server).await;
        let cancel = CancellationToken::new();
        let count = Arc::new(Mutex::new(0u32));
        let count_clone = count.clone();
        let cancel_clone = cancel.clone();

        let handle = tokio::spawn(async move {
            w.run(49, cancel_clone, |_deposit| {
                let count = count.clone();
                async move {
                    *count.lock().unwrap() += 1;
                }
            })
            .await;
        });

        // Two ticks → same deposit must appear only once.
        tokio::time::sleep(Duration::from_millis(250)).await;
        cancel.cancel();
        handle.await.unwrap();

        assert_eq!(
            *count_clone.lock().unwrap(),
            1,
            "same deposit must not be credited twice"
        );
    }

    // ── Test: watcher recovers from Horizon errors ────────────────────────────

    #[tokio::test]
    async fn watcher_continues_after_horizon_error() {
        let server = MockServer::start().await;

        // First call: 503
        Mock::given(method("GET"))
            .and(path("/"))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(1)
            .mount(&server)
            .await;

        // Subsequent calls: valid response
        mount_root(&server, 10).await;
        mount_empty_payments(&server).await;

        let w = watcher(&server).await;
        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();

        let handle = tokio::spawn(async move {
            w.run(10, cancel_clone, |_| async {}).await;
        });

        // Give it enough time to retry and succeed.
        tokio::time::sleep(Duration::from_millis(300)).await;
        cancel.cancel();
        // The watcher must not have panicked.
        handle
            .await
            .expect("watcher task must not panic after error");
    }

    // ── Test: cancellation stops the loop promptly ────────────────────────────

    #[tokio::test]
    async fn watcher_stops_on_cancellation() {
        let server = MockServer::start().await;
        mount_root(&server, 5).await;
        mount_empty_payments(&server).await;

        let w = watcher(&server).await;
        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();

        let handle = tokio::spawn(async move {
            w.run(5, cancel_clone, |_| async {}).await;
        });

        // Cancel almost immediately.
        tokio::time::sleep(Duration::from_millis(20)).await;
        cancel.cancel();

        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("watcher did not stop within 2 s after cancellation")
            .expect("watcher task panicked");
    }

    #[tokio::test]
    async fn watcher_reports_eurc_deposit_when_enabled() {
        let server = MockServer::start().await;
        let custody = g_account(1);
        let muxed = muxed_deposit_address(&custody, 11).unwrap();

        mount_root(&server, 100).await;
        Mock::given(method("GET"))
            .and(path(format!("/accounts/{custody}/payments")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "_embedded": { "records": [
                    {
                        "paging_token": "206158434309",
                        "type": "payment",
                        "transaction_hash": "eeff00",
                        "transaction_successful": true,
                        "to": custody,
                        "to_muxed": muxed,
                        "asset_type": "credit_alphanum4",
                        "asset_code": "EURC",
                        "asset_issuer": StellarNetwork::Testnet.eurc_issuer(),
                        "amount": "12.3456789",
                        "transaction": { "ledger": 99, "successful": true }
                    }
                ]}
            })))
            .mount(&server)
            .await;

        let config = StellarConfig::new(StellarNetwork::Testnet, Some(server.uri()), &custody)
            .unwrap()
            .with_eurc_enabled(true);
        let client = StellarClient::new(config).unwrap();
        let w = StellarWatcher::new(client, Duration::from_millis(50));

        let cancel = CancellationToken::new();
        let collected: Arc<Mutex<Vec<ObservedDeposit>>> = Arc::new(Mutex::new(Vec::new()));
        let collected_clone = collected.clone();
        let cancel_clone = cancel.clone();

        let handle = tokio::spawn(async move {
            w.run(99, cancel_clone, |deposit| {
                let collected = collected.clone();
                async move {
                    collected.lock().unwrap().push(deposit);
                }
            })
            .await;
        });

        tokio::time::sleep(Duration::from_millis(200)).await;
        cancel.cancel();
        handle.await.unwrap();

        let deposits = collected_clone.lock().unwrap();
        assert_eq!(deposits.len(), 1);
        assert_eq!(
            deposits[0].money,
            engipay_core::Money::from_minor(engipay_core::Asset::Eurc, 123_456_789)
        );
        assert_eq!(deposits[0].address, muxed);
    }

    // ── Unsupported incoming payments: refund or flag ─────────────────────────

    fn unsupported(reference: &str, sender: &str, stroops: i64) -> UnsupportedIncomingPayment {
        UnsupportedIncomingPayment {
            reference: reference.to_owned(),
            sender: sender.to_owned(),
            asset_code: "USDC".to_owned(),
            asset_issuer: g_account(3),
            amount_stroops: stroops,
            counterfeit_usdc: true,
        }
    }

    #[test]
    fn unsupported_payment_with_trustline_is_refunded_not_credited() {
        let payment = unsupported("stellar:fake:1", &g_account(2), 500_000_000);
        let plan = plan_unsupported_refund(&payment, true);
        let UnsupportedPlan::Refund(request) = plan else {
            panic!("an amount above the dust threshold must be refunded");
        };
        assert_eq!(request.destination, g_account(2));
        assert_eq!(request.asset_code, "USDC");
        assert_eq!(request.asset_issuer, g_account(3));
        assert_eq!(request.amount_stroops, 500_000_000);
    }

    #[test]
    fn unsupported_payment_below_the_dust_threshold_is_flagged() {
        let below = unsupported("stellar:dust:1", &g_account(2), REFUND_DUST_THRESHOLD_STROOPS - 1);
        assert_eq!(
            plan_unsupported_refund(&below, true),
            UnsupportedPlan::Flag("below_dust_threshold")
        );
        let at_threshold =
            unsupported("stellar:edge:1", &g_account(2), REFUND_DUST_THRESHOLD_STROOPS);
        assert!(matches!(
            plan_unsupported_refund(&at_threshold, true),
            UnsupportedPlan::Refund(_)
        ));
    }

    #[test]
    fn unsupported_payment_without_a_trustline_is_flagged() {
        let payment = unsupported("stellar:notrust:1", &g_account(2), 500_000_000);
        assert_eq!(
            plan_unsupported_refund(&payment, false),
            UnsupportedPlan::Flag("no_trustline")
        );
    }

    #[test]
    fn unsupported_payment_without_a_sender_or_amount_is_flagged() {
        let no_sender = unsupported("stellar:nosender:1", "", 500_000_000);
        assert_eq!(
            plan_unsupported_refund(&no_sender, true),
            UnsupportedPlan::Flag("missing_sender_or_amount")
        );
        let no_amount = unsupported("stellar:noamount:1", &g_account(2), 0);
        assert_eq!(
            plan_unsupported_refund(&no_amount, true),
            UnsupportedPlan::Flag("missing_sender_or_amount")
        );
    }
}
