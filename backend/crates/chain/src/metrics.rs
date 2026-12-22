//! Prometheus-format metrics for the chain service.
//!
//! Each metric is a global atomic counter or gauge so handlers and the watcher
//! loop can update them without holding a lock, and the `/metrics` handler
//! reads them in a single pass.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

static HOT_WALLET_BALANCES: LazyLock<Mutex<BTreeMap<(String, String), i128>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

// ── Reconciliation metrics ───────────────────────────────────────────────────

/// The latest reconciliation run recorded for one (chain, asset) pair.
///
/// Amounts are the asset's smallest units. `discrepancy` is
/// `custody_balance - ledger_liability`, so negative means shortfall.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconciliationSample {
    pub ledger_liability: i128,
    pub custody_balance: i128,
    pub discrepancy: i128,
    /// Unix seconds of the run that produced this sample.
    pub ran_at_unix: u64,
}

static RECONCILIATION_RUNS: LazyLock<Mutex<BTreeMap<(String, String), ReconciliationSample>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// Records the latest reconciliation run for one chain and asset.
///
/// Later calls for the same pair replace the earlier sample, so the metrics
/// endpoint always exposes exactly one latest run per chain and asset.
pub fn set_reconciliation_run(
    chain: &str,
    asset: &str,
    ledger_liability: i128,
    custody_balance: i128,
    discrepancy: i128,
) {
    let ran_at_unix = u64::try_from(chrono::Utc::now().timestamp()).unwrap_or(0);
    let sample = ReconciliationSample {
        ledger_liability,
        custody_balance,
        discrepancy,
        ran_at_unix,
    };
    if let Ok(mut runs) = RECONCILIATION_RUNS.lock() {
        runs.insert((chain.to_owned(), asset.to_owned()), sample);
    }
}

/// Reads back the latest reconciliation sample for one chain and asset.
pub fn reconciliation_sample(chain: &str, asset: &str) -> Option<ReconciliationSample> {
    RECONCILIATION_RUNS
        .lock()
        .ok()
        .and_then(|runs| runs.get(&(chain.to_owned(), asset.to_owned())).copied())
}

/// Updates the latest on-chain hot-wallet balance in the asset's smallest unit.
pub fn set_hot_wallet_balance(chain: &str, asset: &str, balance: i128) {
    if let Ok(mut balances) = HOT_WALLET_BALANCES.lock() {
        balances.insert((chain.to_owned(), asset.to_owned()), balance);
    }
}

// ── HTTP request metrics ──────────────────────────────────────────────────────

pub static REQUESTS_ESTIMATE_FEE: AtomicU64 = AtomicU64::new(0);
pub static REQUESTS_CREATE_WALLET: AtomicU64 = AtomicU64::new(0);

/// Cumulative request processing time in microseconds, split by route.
pub static DURATION_US_ESTIMATE_FEE: AtomicU64 = AtomicU64::new(0);
pub static DURATION_US_CREATE_WALLET: AtomicU64 = AtomicU64::new(0);

// ── Watcher metrics ───────────────────────────────────────────────────────────

/// Ledger sequence of the last batch processed by the deposit watcher.
pub static LAST_PROCESSED_LEDGER: AtomicU64 = AtomicU64::new(0);

/// Latest ledger reported by Horizon on the most recent watcher poll.
pub static LATEST_HORIZON_LEDGER: AtomicU64 = AtomicU64::new(0);

/// Lag in ledgers between the watcher cursor and Horizon's tip (tip − last processed).
pub static WATCHER_LAG_LEDGERS: AtomicU64 = AtomicU64::new(0);

/// Total deposits forwarded to the creditor since start.
pub static DEPOSITS_CREDITED: AtomicU64 = AtomicU64::new(0);

/// Current size of the dead-letter queue (best-effort; updated each poll).
pub static DLQ_SIZE: AtomicU64 = AtomicU64::new(0);

// ── Withdrawal metrics ────────────────────────────────────────────────────────

pub static WITHDRAWALS_SENT: AtomicU64 = AtomicU64::new(0);
pub static WITHDRAWALS_FAILED: AtomicU64 = AtomicU64::new(0);

// ── Renderer ─────────────────────────────────────────────────────────────────

/// Renders all metrics in Prometheus text exposition format (version 0.0.4).
pub fn render() -> String {
    use Ordering::Relaxed;

    let mut out = String::with_capacity(1_024);

    write_counter(
        &mut out,
        "chain_http_requests_total",
        "Total requests received by the chain service internal HTTP API.",
        &[
            ("estimate_fee", REQUESTS_ESTIMATE_FEE.load(Relaxed)),
            ("create_wallet", REQUESTS_CREATE_WALLET.load(Relaxed)),
        ],
    );

    write_gauge(
        &mut out,
        "chain_http_request_duration_us_total",
        "Cumulative request-processing time in microseconds.",
        &[
            ("estimate_fee", DURATION_US_ESTIMATE_FEE.load(Relaxed)),
            ("create_wallet", DURATION_US_CREATE_WALLET.load(Relaxed)),
        ],
    );

    write_simple(
        &mut out,
        "chain_last_processed_ledger",
        "gauge",
        "Ledger sequence of the most recent batch processed by the deposit watcher.",
        LAST_PROCESSED_LEDGER.load(Relaxed),
    );

    write_simple(
        &mut out,
        "chain_latest_horizon_ledger",
        "gauge",
        "Latest ledger sequence reported by Horizon on the most recent watcher poll.",
        LATEST_HORIZON_LEDGER.load(Relaxed),
    );

    write_simple(
        &mut out,
        "chain_watcher_lag_ledgers",
        "gauge",
        "Lag in ledgers between the watcher cursor and Horizon's tip.",
        WATCHER_LAG_LEDGERS.load(Relaxed),
    );

    write_simple(
        &mut out,
        "chain_deposits_credited_total",
        "counter",
        "Deposits forwarded to the creditor since start.",
        DEPOSITS_CREDITED.load(Relaxed),
    );

    write_simple(
        &mut out,
        "chain_dlq_size",
        "gauge",
        "Number of items currently in the dead-letter queue.",
        DLQ_SIZE.load(Relaxed),
    );

    write_counter(
        &mut out,
        "chain_withdrawals_total",
        "Withdrawal broadcast attempts split by outcome.",
        &[
            ("sent", WITHDRAWALS_SENT.load(Relaxed)),
            ("failed", WITHDRAWALS_FAILED.load(Relaxed)),
        ],
    );

    if let Ok(balances) = HOT_WALLET_BALANCES.lock() {
        out.push_str("# HELP chain_hot_wallet_balance_minor Current hot-wallet balance in the asset's smallest unit.\n");
        out.push_str("# TYPE chain_hot_wallet_balance_minor gauge\n");
        for ((chain, asset), value) in balances.iter() {
            out.push_str(&format!(
                "chain_hot_wallet_balance_minor{{chain=\"{chain}\",asset=\"{asset}\"}} {value}\n"
            ));
        }
    }

    if let Ok(runs) = RECONCILIATION_RUNS.lock() {
        out.push_str("# HELP chain_reconciliation_last_run_timestamp_seconds Unix time of the latest reconciliation run.\n");
        out.push_str("# TYPE chain_reconciliation_last_run_timestamp_seconds gauge\n");
        for ((chain, asset), sample) in runs.iter() {
            out.push_str(&format!(
                "chain_reconciliation_last_run_timestamp_seconds{{chain=\"{chain}\",asset=\"{asset}\"}} {}\n",
                sample.ran_at_unix
            ));
        }
        out.push_str("# HELP chain_reconciliation_ledger_liability_minor Ledger liability in the asset's smallest unit at the latest reconciliation run.\n");
        out.push_str("# TYPE chain_reconciliation_ledger_liability_minor gauge\n");
        for ((chain, asset), sample) in runs.iter() {
            out.push_str(&format!(
                "chain_reconciliation_ledger_liability_minor{{chain=\"{chain}\",asset=\"{asset}\"}} {}\n",
                sample.ledger_liability
            ));
        }
        out.push_str("# HELP chain_reconciliation_custody_balance_minor On-chain custody balance in the asset's smallest unit at the latest reconciliation run.\n");
        out.push_str("# TYPE chain_reconciliation_custody_balance_minor gauge\n");
        for ((chain, asset), sample) in runs.iter() {
            out.push_str(&format!(
                "chain_reconciliation_custody_balance_minor{{chain=\"{chain}\",asset=\"{asset}\"}} {}\n",
                sample.custody_balance
            ));
        }
        out.push_str("# HELP chain_reconciliation_discrepancy_minor Custody balance minus ledger liability at the latest reconciliation run. The value is asset-level across the asset's networks; negative means shortfall.\n");
        out.push_str("# TYPE chain_reconciliation_discrepancy_minor gauge\n");
        for ((chain, asset), sample) in runs.iter() {
            out.push_str(&format!(
                "chain_reconciliation_discrepancy_minor{{chain=\"{chain}\",asset=\"{asset}\"}} {}\n",
                sample.discrepancy
            ));
        }
    }

    out
}

fn write_counter(out: &mut String, name: &str, help: &str, rows: &[(&str, u64)]) {
    out.push_str(&format!("# HELP {name} {help}\n# TYPE {name} counter\n"));
    for (label, value) in rows {
        out.push_str(&format!("{name}{{route=\"{label}\"}} {value}\n"));
    }
}

fn write_gauge(out: &mut String, name: &str, help: &str, rows: &[(&str, u64)]) {
    out.push_str(&format!("# HELP {name} {help}\n# TYPE {name} gauge\n"));
    for (label, value) in rows {
        out.push_str(&format!("{name}{{route=\"{label}\"}} {value}\n"));
    }
}

fn write_simple(out: &mut String, name: &str, kind: &str, help: &str, value: u64) {
    out.push_str(&format!(
        "# HELP {name} {help}\n# TYPE {name} {kind}\n{name} {value}\n"
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_start_at_zero() {
        // These are global statics; we only verify the render is well-formed.
        let output = render();
        assert!(output.contains("chain_http_requests_total"));
        assert!(output.contains("chain_deposits_credited_total"));
        assert!(output.contains("chain_dlq_size"));
        assert!(output.contains("chain_last_processed_ledger"));
        assert!(output.contains("chain_withdrawals_total"));
    }

    #[test]
    fn latest_reconciliation_run_is_exposed_per_chain_and_asset() {
        set_reconciliation_run("stellar", "XLM", 1_000, 900, -100);
        set_reconciliation_run("bitcoin", "BTC", 50, 50, 0);

        let sample = reconciliation_sample("stellar", "XLM")
            .expect("the latest XLM run must be readable back");
        assert_eq!(sample.discrepancy, -100);
        assert_eq!(sample.custody_balance, 900);
        assert_eq!(sample.ledger_liability, 1_000);
        assert!(sample.ran_at_unix > 0);

        let output = render();
        assert!(output.contains(
            "chain_reconciliation_discrepancy_minor{chain=\"stellar\",asset=\"XLM\"} -100"
        ));
        assert!(
            output.contains(
                "chain_reconciliation_discrepancy_minor{chain=\"bitcoin\",asset=\"BTC\"} 0"
            )
        );
        assert!(output.contains(
            "chain_reconciliation_ledger_liability_minor{chain=\"stellar\",asset=\"XLM\"} 1000"
        ));
        assert!(output.contains(
            "chain_reconciliation_custody_balance_minor{chain=\"stellar\",asset=\"XLM\"} 900"
        ));
        assert!(output.contains(
            "chain_reconciliation_last_run_timestamp_seconds{chain=\"bitcoin\",asset=\"BTC\"}"
        ));
    }

    #[test]
    fn a_newer_reconciliation_run_replaces_the_older_one() {
        set_reconciliation_run("base", "USDC", 2_000, 2_000, 0);
        set_reconciliation_run("base", "USDC", 2_000, 1_800, -200);

        let output = render();
        assert!(output.contains(
            "chain_reconciliation_discrepancy_minor{chain=\"base\",asset=\"USDC\"} -200"
        ));
        // Only one sample per pair is exposed, never both.
        let occurrences = output
            .matches("chain_reconciliation_discrepancy_minor{chain=\"base\",asset=\"USDC\"}")
            .count();
        assert_eq!(occurrences, 1);
    }

    #[test]
    fn counter_increments_are_visible_in_render() {
        // Snapshot before, increment, snapshot after.
        let before = DEPOSITS_CREDITED.load(Ordering::Relaxed);
        DEPOSITS_CREDITED.fetch_add(1, Ordering::Relaxed);
        let after = DEPOSITS_CREDITED.load(Ordering::Relaxed);
        assert_eq!(after, before + 1, "counter must increment");

        // The rendered output must contain the new value.
        let output = render();
        assert!(
            output.contains(&format!("chain_deposits_credited_total {after}")),
            "rendered output must reflect incremented counter"
        );

        // Restore to avoid interfering with other tests.
        DEPOSITS_CREDITED.fetch_sub(1, Ordering::Relaxed);
    }
}
