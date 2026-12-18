//! Daily ledger reconciliation against on-chain custody balances (Stellar and Base).
//!
//! Each run:
//!   1. Fetches the custody account's current balances from each configured chain.
//!   2. Queries `ledger_postings` for the total user liability per asset.
//!   3. Computes `discrepancy = custody_balance - ledger_liability`.
//!   4. Persists the result in `reconciliation_runs`.
//!   5. Logs at `error!` if the discrepancy is negative (shortfall) or exceeds
//!      the configured surplus tolerance, so alert pipelines can fire.
//!
//! Base is included when a [`BaseClient`] is supplied to [`ReconcileWorker::with_base`].
//! ETH and USDC balances are summed across all custody and hot-wallet addresses
//! configured in the client.  A temporarily unreachable Base RPC is treated as
//! a **failed run** (the whole tick returns an error), not a zero balance —
//! recording a spurious zero would create a false shortfall alert.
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

use crate::evm::BaseClient;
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
    #[error("could not read Stellar custody balance: {0}")]
    Chain(#[from] crate::ChainError),
}

/// Reconciles the ledger against on-chain custody balances on a configurable
/// interval.  Stellar is always included; Base ETH and USDC are added when a
/// [`BaseClient`] is supplied via [`Self::with_base`].
pub struct ReconcileWorker {
    store: PostgresLedgerStore,
    stellar: StellarClient,
    /// Optional Base client — when present, ETH and USDC are reconciled.
    base: Option<BaseClient>,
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
            base: None,
            surplus_tolerance,
        }
    }

    /// Attaches a Base client so ETH and USDC are included in every run.
    pub fn with_base(mut self, client: BaseClient) -> Self {
        self.base = Some(client);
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
    /// Fetches custody balances from Stellar (and Base when configured), queries
    /// ledger liabilities, persists each result, and emits structured alert logs
    /// for any discrepancy outside tolerance.
    ///
    /// A temporarily unreachable RPC on any chain causes the whole tick to fail
    /// and return an error — no partial run is recorded.
    pub async fn tick(&self) -> Result<Vec<AssetReport>, ReconcileError> {
        // --- 1. Fetch on-chain custody balances ---

        // Collect Stellar balances (XLM + USDC on Stellar).
        let stellar_balances = self.stellar.custody_balances().await?;

        // Collect Base balances (ETH + USDC on Base) when a client is configured.
        // A failed Base RPC propagates as an error — we never record a zero.
        let base_balances: Vec<(Asset, i128)> = if let Some(ref base) = self.base {
            base.custody_balances().await?
        } else {
            vec![]
        };

        // --- 2. Fetch ledger liabilities ---
        let liabilities = self.store.total_liability_by_asset().await?;

        // Build a lookup: asset → ledger total
        let mut liability_map: std::collections::HashMap<Asset, i128> =
            liabilities.into_iter().collect();

        // Merge on-chain balances: each asset gets the sum across all chains
        // it appears on (USDC can appear on both Stellar and Base).
        let mut chain_map: std::collections::HashMap<Asset, i128> =
            std::collections::HashMap::new();
        for (asset, amount) in stellar_balances.into_iter().chain(base_balances) {
            let entry = chain_map.entry(asset).or_insert(0);
            *entry = entry.checked_add(amount).ok_or_else(|| {
                crate::ChainError::Unavailable(format!("custody balance overflow for {asset}"))
            })?;
        }

        // Determine the set of assets to reconcile: all assets that appear on
        // at least one configured chain.
        let assets_to_reconcile: Vec<Asset> = Asset::ALL
            .into_iter()
            .filter(|a| {
                a.is_on(engipay_core::Chain::Stellar)
                    || (self.base.is_some() && a.is_on(engipay_core::Chain::Base))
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

    // Tests that use a live database are behind the `integration` feature so
    // the unit-test suite (which has no Postgres) can still run.  The mocked-
    // RPC tests below run with `cargo test --workspace` and no database needed.

    // ── Mocked-RPC reconciliation tests ──────────────────────────────────────

    /// Helper: build a [`BaseClient`] pointing at a mock server, watching `addr`.
    fn base_client_for(server_uri: &str, addr: &str) -> BaseClient {
        BaseClient::new(
            crate::evm::BaseNetwork::Mainnet,
            server_uri,
            &[addr.to_owned()],
        )
        .unwrap()
    }

    /// Mounts an `eth_getBalance` mock response on the wiremock server.
    async fn mount_eth_balance(server: &wiremock::MockServer, addr: &str, balance_hex: &str) {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, ResponseTemplate};

        Mock::given(method("POST"))
            .and(path("/"))
            .and(body_partial_json(serde_json::json!({
                "method": "eth_getBalance",
                "params": [addr, "latest"]
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "result": balance_hex
            })))
            .mount(server)
            .await;
    }

    /// Mounts an `eth_call` (balanceOf) mock response.
    async fn mount_usdc_balance(server: &wiremock::MockServer, balance_hex: &str) {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, ResponseTemplate};

        Mock::given(method("POST"))
            .and(path("/"))
            .and(body_partial_json(
                serde_json::json!({ "method": "eth_call" }),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "result": balance_hex
            })))
            .mount(server)
            .await;
    }

    /// Mounts an `eth_call` that returns a JSON-RPC error — simulates a
    /// temporarily unreachable or broken RPC.
    async fn mount_usdc_balance_error(server: &wiremock::MockServer) {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, ResponseTemplate};

        Mock::given(method("POST"))
            .and(path("/"))
            .and(body_partial_json(
                serde_json::json!({ "method": "eth_call" }),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "jsonrpc": "2.0", "id": 1,
                "error": { "code": -32000, "message": "execution reverted" }
            })))
            .mount(server)
            .await;
    }

    /// An unreachable Base RPC must propagate as an error so the run is
    /// marked failed rather than recording a spurious zero balance.
    #[tokio::test]
    async fn unreachable_base_rpc_is_a_failed_run_not_zero() {
        let server = wiremock::MockServer::start().await;
        let addr = "0xaaaa000000000000000000000000000000000001";

        // ETH balance succeeds, but USDC call fails.
        mount_eth_balance(&server, addr, "0x0").await;
        mount_usdc_balance_error(&server).await;

        let client = base_client_for(&server.uri(), addr);
        let result = client.custody_balances().await;
        assert!(
            result.is_err(),
            "a failed RPC should be an error, not Ok(zero)"
        );
    }

    /// When Base balances are present and the ledger shows a lower liability,
    /// the discrepancy must be computed correctly and be positive (surplus).
    #[tokio::test]
    async fn base_discrepancy_is_reported_correctly() {
        let server = wiremock::MockServer::start().await;
        let addr = "0xbbbb000000000000000000000000000000000002";

        // 1 ETH on-chain (1e18 wei), 500 USDC (500_000_000 units at 6 decimals).
        mount_eth_balance(&server, addr, "0xde0b6b3a7640000").await;
        // 500 USDC = 0x1DCD6500 in hex (500_000_000 decimal).
        mount_usdc_balance(
            &server,
            "0x000000000000000000000000000000000000000000000000000000001dcd6500",
        )
        .await;

        let client = base_client_for(&server.uri(), addr);
        let balances = client.custody_balances().await.unwrap();

        // Find ETH and USDC entries.
        let eth_balance = balances
            .iter()
            .find(|(a, _)| *a == Asset::Eth)
            .map(|(_, b)| *b)
            .unwrap();
        let usdc_balance = balances
            .iter()
            .find(|(a, _)| *a == Asset::Usdc)
            .map(|(_, b)| *b)
            .unwrap();

        assert_eq!(eth_balance, 1_000_000_000_000_000_000i128, "1 ETH in wei");
        assert_eq!(usdc_balance, 500_000_000i128, "500 USDC in 6-decimal units");

        // Now check AssetReport discrepancy logic using a lower liability.
        let eth_report = AssetReport::new(Asset::Eth, 900_000_000_000_000_000, eth_balance);
        assert_eq!(
            eth_report.discrepancy, 100_000_000_000_000_000,
            "surplus of 0.1 ETH"
        );

        let usdc_report = AssetReport::new(Asset::Usdc, 600_000_000, usdc_balance);
        assert_eq!(
            usdc_report.discrepancy, -100_000_000,
            "shortfall of 100 USDC"
        );
    }
}
