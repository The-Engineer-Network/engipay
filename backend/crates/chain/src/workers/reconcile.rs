//! Daily ledger reconciliation against on-chain custody balances.
//!
//! Each run:
//!   1. Fetches the custody account's current balances from each configured chain.
//!   2. Queries `ledger_postings` for the total user liability per asset.
//!   3. Computes `discrepancy = custody_balance - ledger_liability`.
//!   4. Persists the result in `reconciliation_runs`.
//!   5. Hands every report to [`crate::alert::ReconciliationAlerter`], which
//!      logs a breach and delivers one deduplicated webhook alert when the
//!      discrepancy exceeds the asset's threshold. Two consecutive failed runs
//!      alert as well, so a reconciliation that cannot even read custody is
//!      also reported.
//!   6. Publishes the latest run per chain and asset on the chain service's
//!      `/metrics` endpoint through [`crate::metrics::set_reconciliation_run`].
//!
//! The worker follows the same `run()` + `tick()` pattern as
//! [`super::withdrawal::WithdrawalWorker`] and uses a [`CancellationToken`] for
//! clean shutdown.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

use engipay_core::{Asset, Chain};
use engipay_ledger::postgres::PostgresLedgerStore;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::alert::ReconciliationAlerter;
use crate::bitcoin::BitcoinEsploraClient;
use crate::evm::BaseClient;
use crate::metrics;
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

/// The chain labels a reconciliation run reports an asset under, given which
/// chain clients are attached. Pure so the labelling is testable.
fn chain_labels(
    base_configured: bool,
    bitcoin_configured: bool,
    asset: Asset,
) -> Vec<&'static str> {
    let mut chains = Vec::new();
    if asset.is_on(Chain::Stellar) {
        chains.push("stellar");
    }
    if base_configured && asset.is_on(Chain::Base) {
        chains.push("base");
    }
    if bitcoin_configured && asset.is_on(Chain::Bitcoin) {
        chains.push("bitcoin");
    }
    chains
}

/// The result of a single reconciliation pass for one asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetReport {
    pub asset: Asset,
    /// What the ledger says EngiPay owes users (sum of all user postings).
    pub ledger_liability: i128,
    /// What the custody accounts report holding for this asset, summed across
    /// every configured chain.
    pub custody_balance: i128,
    /// `custody_balance - ledger_liability`. Negative = shortfall.
    pub discrepancy: i128,
    /// The chains this run reconciled the asset on, used for alert payloads
    /// and metric labels.
    pub chains: Vec<&'static str>,
}

impl AssetReport {
    fn new(asset: Asset, ledger_liability: i128, custody_balance: i128) -> Self {
        let discrepancy = custody_balance.wrapping_sub(ledger_liability);
        Self {
            asset,
            ledger_liability,
            custody_balance,
            discrepancy,
            chains: Vec::new(),
        }
    }
}

/// Errors that can occur during a reconciliation tick.
#[derive(Debug, thiserror::Error)]
pub enum ReconcileError {
    #[error("could not read ledger liabilities: {0}")]
    Ledger(#[from] engipay_ledger::LedgerError),
    #[error("could not read Stellar custody balance: {0}")]
    Chain(#[from] crate::ChainError),
}

/// Reconciles the ledger against on-chain custody balances on a configurable interval.
///
/// Stellar is always reconciled when a `StellarClient` is provided. Base and
/// Bitcoin are reconciled only when their respective clients are set via
/// [`ReconcileWorker::with_base`] and [`ReconcileWorker::with_bitcoin`].
pub struct ReconcileWorker {
    store: PostgresLedgerStore,
    stellar: StellarClient,
    base: Option<BaseClient>,
    bitcoin: Option<BitcoinEsploraClient>,
    surplus_tolerance: i128,
    alerter: ReconciliationAlerter,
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
            base: None,
            bitcoin: None,
            surplus_tolerance,
            alerter: ReconciliationAlerter::from_env(surplus_tolerance),
        }
    }

    /// Attaches a Base client so ETH and USDC on Base are reconciled each tick.
    pub fn with_base(mut self, client: BaseClient) -> Self {
        self.base = Some(client);
        self
    }

    /// Attaches a Bitcoin Esplora client so BTC is reconciled each tick.
    pub fn with_bitcoin(mut self, client: BitcoinEsploraClient) -> Self {
        self.bitcoin = Some(client);
        self
    }

    /// The chain labels this run reconciles `asset` under.
    fn chains_for(&self, asset: Asset) -> Vec<&'static str> {
        chain_labels(self.base.is_some(), self.bitcoin.is_some(), asset)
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
                    metrics::RECONCILE_RUNS_COMPLETED.fetch_add(1, Ordering::Relaxed);
                    self.alerter.note_run_succeeded().await;
                    info!(assets = reports.len(), "reconciliation run complete");
                }
                Err(error) => {
                    metrics::RECONCILE_RUNS_FAILED.fetch_add(1, Ordering::Relaxed);
                    self.alerter.note_run_failed().await;
                    warn!(%error, "reconciliation run failed; will retry next interval");
                }
            }
        }
    }

    /// Runs one full reconciliation pass.
    ///
    /// Fetches custody balances from every configured chain and ledger
    /// liabilities, persists each result, publishes the latest run per chain
    /// and asset on `/metrics`, and evaluates the alert thresholds.
    pub async fn tick(&self) -> Result<Vec<AssetReport>, ReconcileError> {
        // --- 1. Fetch on-chain custody balances from all configured chains ---
        // Kept per chain-and-asset so metrics can label custody by chain, then
        // summed per asset for the report the ledger can actually be compared
        // against: liabilities are recorded per asset, never per chain.
        let mut custody_by_chain: HashMap<(&'static str, Asset), i128> = HashMap::new();
        let mut custody_by_asset: HashMap<Asset, i128> = HashMap::new();
        let mut add = |chain: &'static str, asset: Asset, balance: i128| {
            *custody_by_chain.entry((chain, asset)).or_insert(0) += balance;
            *custody_by_asset.entry(asset).or_insert(0) += balance;
        };

        // Stellar (always present).
        for (asset, balance) in self.stellar.custody_balances().await? {
            add("stellar", asset, balance);
        }

        // Base (optional).
        if let Some(ref base) = self.base {
            match base.custody_balances().await {
                Ok(balances) => {
                    for (asset, balance) in balances {
                        add("base", asset, balance);
                    }
                }
                Err(e) => {
                    warn!(error = %e, "could not read Base custody balances; skipping Base in this run");
                }
            }
        }

        // Bitcoin (optional).
        if let Some(ref btc) = self.bitcoin {
            match btc.custody_balance_sats().await {
                Ok(sats) => {
                    add("bitcoin", Asset::Btc, i128::from(sats));
                }
                Err(e) => {
                    warn!(error = %e, "could not read Bitcoin custody balance; skipping BTC in this run");
                }
            }
        }

        // --- 2. Fetch ledger liabilities ---
        let liabilities = self.store.total_liability_by_asset().await?;

        // Build a lookup: asset → ledger total
        let mut liability_map: HashMap<Asset, i128> = liabilities.into_iter().collect();

        // All assets that could appear across any configured chain.
        let all_assets: Vec<Asset> = Asset::ALL.into_iter().collect();

        // Only report assets that appear in either the chain map or the ledger.
        let mut reports = Vec::with_capacity(all_assets.len());

        for asset in all_assets {
            // Skip assets with no data from any source this run.
            if !custody_by_asset.contains_key(&asset) && !liability_map.contains_key(&asset) {
                continue;
            }
            let ledger_liability = liability_map.remove(&asset).unwrap_or(0);
            let custody_balance = custody_by_asset.remove(&asset).unwrap_or(0);
            let chains = self.chains_for(asset);

            let mut report = AssetReport::new(asset, ledger_liability, custody_balance);
            report.chains = chains.clone();

            // --- 3. Emit alert logs ---
            if report.discrepancy < 0 {
                tracing::error!(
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

            // --- 5. Publish the latest run per chain and asset ---
            for chain in chains {
                let custody_on_chain = custody_by_chain.get(&(chain, asset)).copied().unwrap_or(0);
                metrics::set_reconciliation_run(
                    chain,
                    asset.symbol(),
                    custody_on_chain,
                    report.ledger_liability,
                    report.discrepancy,
                );
            }

            reports.push(report);
        }

        // --- 6. Evaluate alert thresholds and deliver webhook alerts ---
        self.alerter.process(&reports).await;

        Ok(reports)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_report_computes_discrepancy() {
        let r = AssetReport::new(Asset::Xlm, 1_000, 1_050);
        assert_eq!(r.discrepancy, 50);
        assert_eq!(r.custody_balance, 1_050);
        assert_eq!(r.ledger_liability, 1_000);
        assert!(r.chains.is_empty());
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

    #[test]
    fn chain_labels_follow_the_attached_clients_and_the_assets_networks() {
        // Multi-network assets get one label per configured chain they live on.
        assert_eq!(
            chain_labels(true, true, Asset::Usdc),
            vec!["stellar", "base"]
        );
        // A chain without a client contributes no label.
        assert_eq!(chain_labels(false, true, Asset::Usdc), vec!["stellar"]);
        // Single-network assets never appear under another chain.
        assert_eq!(chain_labels(true, true, Asset::Btc), vec!["bitcoin"]);
        assert_eq!(chain_labels(true, true, Asset::Eth), vec!["base"]);
        assert_eq!(
            chain_labels(true, false, Asset::Eth),
            Vec::<&'static str>::new()
        );
    }
}
