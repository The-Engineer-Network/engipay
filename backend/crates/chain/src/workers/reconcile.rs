//! Daily ledger reconciliation against on-chain custody balances (Stellar and Bitcoin).
//!
//! Each run:
//!   1. Fetches the custody account's current balances from each configured chain.
//!   2. Queries `ledger_postings` for the total user liability per asset.
//!   3. Computes `discrepancy = custody_balance - ledger_liability`.
//!   4. Persists the result in `reconciliation_runs`.
//!   5. Logs at `error!` if the discrepancy is negative (shortfall) or exceeds
//!      the configured surplus tolerance, so alert pipelines can fire.
//!
//! Bitcoin is included when a [`BitcoinCustodyClient`] is supplied to
//! [`ReconcileWorker::with_bitcoin`].  Only confirmed UTXOs are summed — unconfirmed
//! mempool outputs and in-flight withdrawal transactions that have been broadcast
//! but not yet mined are deliberately excluded: the reconciler measures settled
//! on-chain value only.  A temporarily lower on-chain total during a pending
//! withdrawal is expected and not a shortfall.
//!
//! A temporarily unreachable RPC or Esplora endpoint is treated as a **failed
//! run** (the whole tick returns an error), not a zero balance — recording a
//! spurious zero would create a false shortfall alert.
//!
//! The worker follows the same `run()` + `tick()` pattern as
//! [`super::withdrawal::WithdrawalWorker`] and uses a [`CancellationToken`] for
//! clean shutdown.

use std::time::Duration;

use engipay_core::Asset;
use engipay_ledger::postgres::PostgresLedgerStore;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use crate::bitcoin::BitcoinCustodyClient;
use crate::stellar::StellarClient;

/// Default reconciliation interval — once every 24 hours.
pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// Maximum discrepancy (in asset smallest units) before a surplus triggers a
/// warning. A small surplus is normal float; a very large one may indicate
/// unprocessed deposits or accounting errors. Set via
/// `RECONCILE_SURPLUS_TOLERANCE` (default 0 = warn on any surplus too).
///
/// A shortfall (negative discrepancy) always triggers an `error!` regardless
/// of this value.
const DEFAULT_SURPLUS_TOLERANCE: i128 = 0;

/// The result of a single reconciliation pass for one asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetReport {
    pub asset: Asset,
    /// What the ledger says EngiPay owes users (sum of all user postings).
    pub ledger_liability: i128,
    /// What the chain reports the custody account(s) hold.
    pub custody_balance: i128,
    /// `custody_balance - ledger_liability`. Negative = shortfall.
    pub discrepancy: i128,
}

impl AssetReport {
    fn new(asset: Asset, ledger_liability: i128, custody_balance: i128) -> Self {
        let discrepancy = custody_balance.wrapping_sub(ledger_liability);
        Self {
            asset,
            ledger_liability,
            custody_balance,
            discrepancy,
        }
    }
}

/// Errors that can occur during a reconciliation tick.
#[derive(Debug, thiserror::Error)]
pub enum ReconcileError {
    #[error("could not read ledger liabilities: {0}")]
    Ledger(#[from] engipay_ledger::LedgerError),
    #[error("could not read on-chain custody balance: {0}")]
    Chain(#[from] crate::ChainError),
}

/// Reconciles the ledger against on-chain custody balances on a configurable
/// interval.  Stellar is always included; Bitcoin BTC is added when a
/// [`BitcoinCustodyClient`] is supplied via [`Self::with_bitcoin`].
pub struct ReconcileWorker {
    store: PostgresLedgerStore,
    stellar: StellarClient,
    /// Optional Bitcoin client — when present, BTC is reconciled.
    bitcoin: Option<BitcoinCustodyClient>,
    surplus_tolerance: i128,
}

impl ReconcileWorker {
    pub fn new(pool: PgPool, stellar: StellarClient) -> Self {
        let surplus_tolerance = std::env::var("RECONCILE_SURPLUS_TOLERANCE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_SURPLUS_TOLERANCE);
        Self {
            store: PostgresLedgerStore::new(pool),
            stellar,
            bitcoin: None,
            surplus_tolerance,
        }
    }

    /// Attaches a Bitcoin client so BTC is included in every run.
    pub fn with_bitcoin(mut self, client: BitcoinCustodyClient) -> Self {
        self.bitcoin = Some(client);
        self
    }

    /// Runs reconciliation on `interval` until `shutdown` fires.
    ///
    /// The first tick fires immediately on entry so the first report appears in
    /// logs right after startup rather than after one full interval.
    pub async fn run(&self, interval: Duration, shutdown: CancellationToken) {
        let mut ticker = tokio::time::interval(interval);
        // Skip missed ticks: if the service is paused longer than `interval`,
        // run once when it wakes rather than catching up.
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                () = shutdown.cancelled() => {
                    info!("reconciliation worker shutting down");
                    return;
                }
                _ = ticker.tick() => {}
            }

            match self.tick().await {
                Ok(reports) => {
                    info!(assets = reports.len(), "reconciliation run complete");
                }
                Err(error) => {
                    warn!(%error, "reconciliation run failed; will retry next interval");
                }
            }
        }
    }

    /// Runs one full reconciliation pass across all configured chains.
    ///
    /// Fetches custody balances from Stellar (and Bitcoin when configured), queries
    /// ledger liabilities, persists each result, and emits structured alert logs
    /// for any discrepancy outside tolerance.
    ///
    /// A temporarily unreachable endpoint on any chain causes the whole tick to
    /// fail and return an error — no partial run is ever recorded.
    pub async fn tick(&self) -> Result<Vec<AssetReport>, ReconcileError> {
        // --- 1. Fetch on-chain custody balances ---

        // Collect Stellar balances (XLM + USDC on Stellar).
        let stellar_balances = self.stellar.custody_balances().await?;

        // Collect Bitcoin BTC balance when a client is configured.
        // Only confirmed UTXOs are included. Unconfirmed mempool outputs and
        // in-flight withdrawal transactions that have been broadcast but not
        // yet mined are excluded: the reconciler measures settled on-chain
        // value only, so a pending withdrawal temporarily lowering the
        // on-chain total is expected and not a shortfall.
        // A failed Esplora call propagates as an error — we never record a zero.
        let btc_balance: Option<i128> = if let Some(ref btc) = self.bitcoin {
            Some(btc.confirmed_btc_balance().await?)
        } else {
            None
        };

        // --- 2. Fetch ledger liabilities ---
        let liabilities = self.store.total_liability_by_asset().await?;

        // Build a lookup: asset → ledger total
        let mut liability_map: std::collections::HashMap<Asset, i128> =
            liabilities.into_iter().collect();

        // Build a lookup: asset → on-chain balance (Stellar assets).
        let mut chain_map: std::collections::HashMap<Asset, i128> =
            stellar_balances.into_iter().collect();

        // Insert BTC balance when available.
        if let Some(sats) = btc_balance {
            chain_map.insert(Asset::Btc, sats);
        }

        // Determine the set of assets to reconcile: all assets that appear on
        // at least one configured chain.
        let assets_to_reconcile: Vec<Asset> = Asset::ALL
            .into_iter()
            .filter(|a| {
                a.is_on(engipay_core::Chain::Stellar)
                    || (self.bitcoin.is_some() && a.is_on(engipay_core::Chain::Bitcoin))
            })
            .collect();

        let mut reports = Vec::with_capacity(assets_to_reconcile.len());

        for asset in assets_to_reconcile {
            let ledger_liability = liability_map.remove(&asset).unwrap_or(0);
            let custody_balance = chain_map.remove(&asset).unwrap_or(0);

            let report = AssetReport::new(asset, ledger_liability, custody_balance);

            // --- 3. Emit alert logs ---
            if report.discrepancy < 0 {
                error!(
                    %asset,
                    ledger_liability = %report.ledger_liability,
                    custody_balance  = %report.custody_balance,
                    discrepancy      = %report.discrepancy,
                    alert            = "custody_reconciliation_shortfall",
                    "RECONCILIATION: custody balance is below ledger liabilities — shortfall requires immediate review"
                );
            } else if report.discrepancy > self.surplus_tolerance {
                warn!(
                    %asset,
                    ledger_liability = %report.ledger_liability,
                    custody_balance  = %report.custody_balance,
                    discrepancy      = %report.discrepancy,
                    surplus_tolerance = %self.surplus_tolerance,
                    "RECONCILIATION: custody surplus exceeds tolerance — may indicate unprocessed deposits"
                );
            } else {
                info!(
                    %asset,
                    ledger_liability = %report.ledger_liability,
                    custody_balance  = %report.custody_balance,
                    discrepancy      = %report.discrepancy,
                    "reconciliation OK"
                );
            }

            // --- 4. Persist the run ---
            self.store
                .record_reconciliation_run(asset.symbol(), ledger_liability, custody_balance)
                .await?;

            reports.push(report);
        }

        Ok(reports)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn asset_report_computes_discrepancy() {
        let r = AssetReport::new(Asset::Xlm, 1_000, 1_050);
        assert_eq!(r.discrepancy, 50);
        assert_eq!(r.custody_balance, 1_050);
        assert_eq!(r.ledger_liability, 1_000);
    }

    #[test]
    fn asset_report_shortfall_is_negative() {
        let r = AssetReport::new(Asset::Usdc, 5_000, 4_900);
        assert_eq!(r.discrepancy, -100);
    }

    #[test]
    fn asset_report_balanced() {
        let r = AssetReport::new(Asset::Xlm, 9_999, 9_999);
        assert_eq!(r.discrepancy, 0);
    }

    // ── BTC discrepancy cases ─────────────────────────────────────────────────

    /// Custody exactly matches the ledger liability: no discrepancy.
    #[test]
    fn btc_balanced_zero_discrepancy() {
        let custody_sats: i128 = 100_000_000; // 1 BTC
        let r = AssetReport::new(Asset::Btc, custody_sats, custody_sats);
        assert_eq!(r.discrepancy, 0);
        assert_eq!(r.asset, Asset::Btc);
    }

    /// Custody has more BTC than the ledger says it owes: surplus.
    #[test]
    fn btc_surplus_is_positive_discrepancy() {
        let ledger: i128 = 50_000_000; // 0.5 BTC ledger liability
        let custody: i128 = 60_000_000; // 0.6 BTC on-chain
        let r = AssetReport::new(Asset::Btc, ledger, custody);
        assert_eq!(r.discrepancy, 10_000_000, "0.1 BTC surplus");
    }

    /// Custody holds less BTC than the ledger says it owes: shortfall (negative).
    #[test]
    fn btc_shortfall_is_negative_discrepancy() {
        let ledger: i128 = 100_000_000; // 1 BTC ledger liability
        let custody: i128 = 90_000_000; // 0.9 BTC on-chain
        let r = AssetReport::new(Asset::Btc, ledger, custody);
        assert_eq!(r.discrepancy, -10_000_000, "0.1 BTC shortfall");
    }
}
