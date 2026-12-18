//! Withdrawal worker: drains a pending withdrawal queue and dispatches each
//! item to the right chain sender.

use std::pin::Pin;

use engipay_core::{Asset, Chain};
use tracing::{info, warn};

// ── WithdrawalJob ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WithdrawalJob {
    pub id: String,
    pub destination: String,
    /// Amount in the asset's smallest unit (satoshis for BTC, etc.).
    pub amount_minor: i128,
    pub asset: Asset,
    pub chain: Chain,
}

// ── WithdrawalSender ──────────────────────────────────────────────────────────

/// What every chain sender must provide.
///
/// Returns a boxed future so the trait is dyn-compatible and can be stored as
/// `Box<dyn WithdrawalSender>`.
pub trait WithdrawalSender: Send + Sync {
    fn chain(&self) -> Chain;

    fn send<'a>(
        &'a self,
        job: &'a WithdrawalJob,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + 'a>>;
}

// ── WithdrawalWorker ──────────────────────────────────────────────────────────

pub struct WithdrawalWorker {
    senders: Vec<Box<dyn WithdrawalSender>>,
}

impl WithdrawalWorker {
    pub fn new() -> Self {
        Self { senders: Vec::new() }
    }

    pub fn register(&mut self, sender: Box<dyn WithdrawalSender>) {
        self.senders.push(sender);
    }

    fn sender_for(&self, chain: Chain) -> Option<&dyn WithdrawalSender> {
        self.senders.iter().find(|s| s.chain() == chain).map(|b| b.as_ref())
    }

    pub async fn process_batch(&self, jobs: Vec<WithdrawalJob>) -> BatchResult {
        let mut result = BatchResult::default();

        for job in jobs {
            let Some(sender) = self.sender_for(job.chain) else {
                warn!(job_id = %job.id, chain = ?job.chain, "no sender for chain; skipping");
                result.skipped.push(job.id);
                continue;
            };

            match sender.send(&job).await {
                Ok(tx_ref) => {
                    info!(job_id = %job.id, chain = ?job.chain, tx_ref = %tx_ref, "withdrawal broadcast succeeded");
                    result.succeeded.push((job.id, tx_ref));
                }
                Err(error) => {
                    warn!(job_id = %job.id, chain = ?job.chain, %error, "withdrawal broadcast failed");
                    result.failed.push((job.id, error));
                }
            }
        }

        result
    }
}

impl Default for WithdrawalWorker {
    fn default() -> Self {
        Self::new()
    }
}

// ── BatchResult ───────────────────────────────────────────────────────────────

#[derive(Debug, Default, PartialEq, Eq)]
pub struct BatchResult {
    pub succeeded: Vec<(String, String)>,
    pub failed: Vec<(String, String)>,
    pub skipped: Vec<String>,
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn btc_job(id: &str, amount_minor: i128) -> WithdrawalJob {
        WithdrawalJob {
            id: id.to_owned(),
            destination: "bc1qrecipient".to_owned(),
            amount_minor,
            asset: Asset::Btc,
            chain: Chain::Bitcoin,
        }
    }

    fn stellar_job(id: &str) -> WithdrawalJob {
        WithdrawalJob {
            id: id.to_owned(),
            destination: "GCUSTODY".to_owned(),
            amount_minor: 10_000_000,
            asset: Asset::Xlm,
            chain: Chain::Stellar,
        }
    }

    struct FakeBitcoinSender;

    impl WithdrawalSender for FakeBitcoinSender {
        fn chain(&self) -> Chain {
            Chain::Bitcoin
        }
        fn send<'a>(&'a self, job: &'a WithdrawalJob) -> Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + 'a>> {
            let tx_ref = format!("btc-txid-{}", job.id);
            Box::pin(async move { Ok(tx_ref) })
        }
    }

    struct FailingSender;

    impl WithdrawalSender for FailingSender {
        fn chain(&self) -> Chain {
            Chain::Bitcoin
        }
        fn send<'a>(&'a self, _job: &'a WithdrawalJob) -> Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + 'a>> {
            Box::pin(async { Err("simulated broadcast failure".to_owned()) })
        }
    }

    #[tokio::test]
    async fn routes_bitcoin_job_to_bitcoin_sender() {
        let mut worker = WithdrawalWorker::new();
        worker.register(Box::new(FakeBitcoinSender));

        let result = worker.process_batch(vec![btc_job("job-1", 100_000)]).await;

        assert_eq!(result.succeeded.len(), 1);
        assert_eq!(result.failed.len(), 0);
        assert_eq!(result.skipped.len(), 0);
        assert_eq!(result.succeeded[0].0, "job-1");
        assert_eq!(result.succeeded[0].1, "btc-txid-job-1");
    }

    #[tokio::test]
    async fn two_bitcoin_jobs_both_succeed() {
        let mut worker = WithdrawalWorker::new();
        worker.register(Box::new(FakeBitcoinSender));

        let result = worker.process_batch(vec![btc_job("job-a", 50_000), btc_job("job-b", 75_000)]).await;

        assert_eq!(result.succeeded.len(), 2);
        assert_eq!(result.failed.len(), 0);
        assert_eq!(result.skipped.len(), 0);
        let ids: Vec<&str> = result.succeeded.iter().map(|(id, _)| id.as_str()).collect();
        assert!(ids.contains(&"job-a"));
        assert!(ids.contains(&"job-b"));
    }

    #[tokio::test]
    async fn failed_broadcast_is_recorded_in_batch_result() {
        let mut worker = WithdrawalWorker::new();
        worker.register(Box::new(FailingSender));

        let result = worker.process_batch(vec![btc_job("job-fail", 1_000)]).await;

        assert_eq!(result.succeeded.len(), 0);
        assert_eq!(result.failed.len(), 1);
        assert_eq!(result.failed[0].0, "job-fail");
        assert!(result.failed[0].1.contains("simulated broadcast failure"));
    }

    #[tokio::test]
    async fn stellar_job_skipped_when_only_bitcoin_sender_registered() {
        let mut worker = WithdrawalWorker::new();
        worker.register(Box::new(FakeBitcoinSender));

        let result = worker.process_batch(vec![stellar_job("job-stellar")]).await;

        assert_eq!(result.skipped.len(), 1);
        assert_eq!(result.skipped[0], "job-stellar");
        assert_eq!(result.succeeded.len(), 0);
    }

    #[tokio::test]
    async fn empty_batch_returns_empty_result() {
        let worker = WithdrawalWorker::new();
        let result = worker.process_batch(vec![]).await;
        assert_eq!(result, BatchResult::default());
    }

    #[tokio::test]
    async fn mixed_chain_batch_routes_correctly() {
        let mut worker = WithdrawalWorker::new();
        worker.register(Box::new(FakeBitcoinSender));

        let result = worker.process_batch(vec![btc_job("btc-1", 200_000), stellar_job("xlm-1")]).await;

        assert_eq!(result.succeeded.len(), 1);
        assert_eq!(result.succeeded[0].0, "btc-1");
        assert_eq!(result.skipped.len(), 1);
        assert_eq!(result.skipped[0], "xlm-1");
    }
}
