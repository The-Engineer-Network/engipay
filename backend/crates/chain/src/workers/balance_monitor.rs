//! Scheduled hot-wallet balance monitoring.
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use crate::{
    bitcoin::BitcoinEsploraClient, evm::BaseClient, metrics, stellar::StellarClient,
};

pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(60);

pub struct BalanceMonitorWorker {
    pool: PgPool,
    stellar: StellarClient,
    base: Option<BaseClient>,
    bitcoin: Option<BitcoinEsploraClient>,
    floors: HashMap<(String, String), i128>,
    alerted: tokio::sync::Mutex<HashSet<(String, String)>>,
    webhook_url: Option<String>,
    http: reqwest::Client,
}

impl BalanceMonitorWorker {
    pub fn new(
        pool: PgPool,
        stellar: StellarClient,
        base: Option<BaseClient>,
        bitcoin: Option<BitcoinEsploraClient>,
    ) -> Self {
        let mut floors = HashMap::new();
        for (chain, asset, variable) in [
            ("stellar", "XLM", "HOT_WALLET_MIN_STELLAR_XLM"),
            ("stellar", "USDC", "HOT_WALLET_MIN_STELLAR_USDC"),
            ("base", "ETH", "HOT_WALLET_MIN_BASE_ETH"),
            ("base", "USDC", "HOT_WALLET_MIN_BASE_USDC"),
            ("bitcoin", "BTC", "HOT_WALLET_MIN_BITCOIN_BTC"),
        ] {
            if let Ok(value) = std::env::var(variable) {
                if let Ok(value) = value.parse::<i128>() {
                    floors.insert((chain.to_owned(), asset.to_owned()), value);
                }
            }
        }
        Self {
            pool,
            stellar,
            base,
            bitcoin,
            floors,
            alerted: tokio::sync::Mutex::new(HashSet::new()),
            webhook_url: std::env::var("RECONCILIATION_WEBHOOK_URL")
                .ok()
                .filter(|value| !value.trim().is_empty()),
            http: reqwest::Client::new(),
        }
    }

    pub async fn run(&self, interval: Duration, shutdown: CancellationToken) {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => { info!("hot-wallet balance monitor shutting down"); return; }
                _ = ticker.tick() => {}
            }
            if let Err(e) = self.tick().await {
                warn!(error = %e, "hot-wallet balance check failed; retrying next interval");
            }
        }
    }

    pub async fn tick(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let mut balances: HashMap<(String, String), i128> = HashMap::new();
        for (asset, amount) in self.stellar.custody_balances().await? {
            balances.insert(("stellar".into(), asset.symbol().to_owned()), amount);
        }
        if let Some(base) = &self.base {
            for (asset, amount) in base.custody_balances().await? {
                balances.insert(("base".into(), asset.symbol().to_owned()), amount);
            }
        }
        if let Some(bitcoin) = &self.bitcoin {
            balances.insert(
                ("bitcoin".into(), "BTC".into()),
                i128::from(bitcoin.custody_balance_sats().await?),
            );
        }

        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT chain, asset, COALESCE(SUM(amount + estimated_network_fee), 0)::text \
             FROM withdrawals \
             WHERE status IN ('pending_broadcast', 'cooling_off', 'broadcasting') \
             GROUP BY chain, asset",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut queued = HashMap::new();
        for (chain, asset, amount) in rows {
            queued.insert((chain, asset), amount.parse::<i128>()?);
        }

        let mut keys: HashSet<(String, String)> = balances.keys().cloned().collect();
        keys.extend(self.floors.keys().cloned());
        keys.extend(queued.keys().cloned());
        for (chain, asset) in keys {
            if !balances.contains_key(&(chain.clone(), asset.clone())) {
                continue;
            }
            let balance = *balances.get(&(chain.clone(), asset.clone())).unwrap_or(&0);
            let floor = *self.floors.get(&(chain.clone(), asset.clone())).unwrap_or(&0);
            let exposure = *queued.get(&(chain.clone(), asset.clone())).unwrap_or(&0);
            metrics::set_hot_wallet_balance(&chain, &asset, balance);
            let low = is_low_balance(balance, floor, exposure);
            let key = (chain.clone(), asset.clone());
            let mut alerted = self.alerted.lock().await;
            if low && alerted.insert(key.clone()) {
                error!(
                    chain,
                    asset,
                    balance,
                    floor,
                    queued_withdrawal_exposure = exposure,
                    alert = "hot_wallet_low_balance",
                    "hot-wallet balance is below its configured floor or queued withdrawal exposure"
                );
                drop(alerted);
                if let Some(url) = &self.webhook_url {
                    let payload = serde_json::json!({
                        "alert": "hot_wallet_low_balance",
                        "chain": key.0,
                        "asset": key.1,
                        "balance_minor": balance.to_string(),
                        "configured_floor_minor": floor.to_string(),
                        "queued_withdrawal_exposure_minor": exposure.to_string()
                    });
                    if let Err(e) = self
                        .http
                        .post(url)
                        .json(&payload)
                        .send()
                        .await
                        .and_then(|response| response.error_for_status())
                    {
                        warn!(error = %e, "could not deliver hot-wallet alert webhook");
                    }
                } else {
                    warn!("RECONCILIATION_WEBHOOK_URL is unset; hot-wallet alert was logged but not delivered");
                }
            } else if !low {
                alerted.remove(&key);
            }
        }
        Ok(())
    }
}

fn is_low_balance(balance: i128, floor: i128, queued_exposure: i128) -> bool {
    balance < floor || balance < queued_exposure
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_balance_is_triggered_by_floor_or_queued_exposure() {
        assert!(is_low_balance(99, 100, 50));
        assert!(is_low_balance(99, 50, 100));
        assert!(!is_low_balance(100, 100, 100));
    }

    #[tokio::test]
    async fn low_balance_alert_state_is_deduplicated_until_recovery() {
        let alerted = tokio::sync::Mutex::new(HashSet::new());
        let key = ("stellar".to_owned(), "USDC".to_owned());
        let mut state = alerted.lock().await;
        // The first low-balance transition emits an alert; repeated checks do not.
        assert!(is_low_balance(99, 100, 50) && state.insert(key.clone()));
        assert!(!(is_low_balance(99, 100, 50) && state.insert(key.clone())));
        // A healthy balance clears the latch so a later breach alerts again.
        if !is_low_balance(100, 100, 50) {
            state.remove(&key);
        }
        assert!(is_low_balance(99, 100, 50) && state.insert(key));
    }
}
