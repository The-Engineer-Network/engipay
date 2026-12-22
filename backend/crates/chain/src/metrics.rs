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

// ── Reconciliation metrics ───────────────────────────────────────────────────

/// Reconciliation runs that completed successfully since start.
pub static RECONCILE_RUNS_COMPLETED: AtomicU64 = AtomicU64::new(0);
/// Reconciliation runs that failed since start.
pub static RECONCILE_RUNS_FAILED: AtomicU64 = AtomicU64::new(0);
/// Reconciliation alerts delivered to the webhook since start.
pub static RECONCILIATION_ALERTS_SENT: AtomicU64 = AtomicU64::new(0);

/// The latest reconciliation run for one `(chain, asset)` pair.
struct ReconciliationSnapshot {
    /// Custody held on this chain, in the asset's smallest unit.
    custody_balance_minor: i128,
    /// Ledger liability for the asset, in its smallest unit.
    ledger_liability_minor: i128,
    /// `custody_balance - ledger_liability` for the asset.
    discrepancy_minor: i128,
}

static RECONCILIATION_SNAPSHOTS: LazyLock<
    Mutex<BTreeMap<(String, String), ReconciliationSnapshot>>,
> = LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// Records the latest reconciliation run for one chain-and-asset pair.
///
/// `custody_balance_minor` is the balance held on `chain`; the liability and
/// discrepancy are the asset-wide values the run computed, so the same pair of
/// values repeats on every chain label an asset is reconciled on. The rendered
/// help text says so explicitly, because summing those gauges across chains
/// would double-count multi-network assets such as USDC.
pub fn set_reconciliation_run(
    chain: &str,
    asset: &str,
    custody_balance_minor: i128,
    ledger_liability_minor: i128,
    discrepancy_minor: i128,
) {
    if let Ok(mut snapshots) = RECONCILIATION_SNAPSHOTS.lock() {
        snapshots.insert(
            (chain.to_owned(), asset.to_owned()),
            ReconciliationSnapshot {
                custody_balance_minor,
                ledger_liability_minor,
                discrepancy_minor,
            },
        );
    }
}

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

    out.push_str(
        "# HELP chain_reconciliation_runs_total Reconciliation runs split by outcome.\n# TYPE chain_reconciliation_runs_total counter\n",
    );
    for (outcome, value) in [
        ("completed", RECONCILE_RUNS_COMPLETED.load(Relaxed)),
        ("failed", RECONCILE_RUNS_FAILED.load(Relaxed)),
    ] {
        out.push_str(&format!(
            "chain_reconciliation_runs_total{{outcome=\"{outcome}\"}} {value}\n"
        ));
    }

    write_simple(
        &mut out,
        "chain_reconciliation_alerts_sent_total",
        "counter",
        "Reconciliation alerts delivered to the webhook since start.",
        RECONCILIATION_ALERTS_SENT.load(Relaxed),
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

    if let Ok(snapshots) = RECONCILIATION_SNAPSHOTS.lock() {
        out.push_str("# HELP chain_reconciliation_custody_balance_minor Custody held on this chain for the asset, in its smallest unit, from the latest reconciliation run.\n");
        out.push_str("# TYPE chain_reconciliation_custody_balance_minor gauge\n");
        out.push_str("# HELP chain_reconciliation_ledger_liability_minor Ledger liability for the asset from the latest reconciliation run. The value is asset-wide, so it repeats on every chain label of the asset; do not sum across chains.\n");
        out.push_str("# TYPE chain_reconciliation_ledger_liability_minor gauge\n");
        out.push_str("# HELP chain_reconciliation_discrepancy_minor Custody minus ledger liability for the asset from the latest reconciliation run; negative means a shortfall. The value is asset-wide, so it repeats on every chain label of the asset; do not sum across chains.\n");
        out.push_str("# TYPE chain_reconciliation_discrepancy_minor gauge\n");
        for ((chain, asset), snapshot) in snapshots.iter() {
            out.push_str(&format!(
                "chain_reconciliation_custody_balance_minor{{chain=\"{chain}\",asset=\"{asset}\"}} {}\n",
                snapshot.custody_balance_minor
            ));
            out.push_str(&format!(
                "chain_reconciliation_ledger_liability_minor{{chain=\"{chain}\",asset=\"{asset}\"}} {}\n",
                snapshot.ledger_liability_minor
            ));
            out.push_str(&format!(
                "chain_reconciliation_discrepancy_minor{{chain=\"{chain}\",asset=\"{asset}\"}} {}\n",
                snapshot.discrepancy_minor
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
        assert!(output.contains("chain_reconciliation_runs_total"));
        assert!(output.contains("chain_reconciliation_alerts_sent_total"));
    }

    #[test]
    fn the_latest_reconciliation_run_is_exposed_per_chain_and_asset() {
        // Values unique to this test keep the shared static predictable.
        set_reconciliation_run("stellar", "XLM", 1_004, 1_009, 5);
        set_reconciliation_run("base", "USDC", 2_000, 2_100, 100);
        let output = render();
        assert!(output.contains(
            "chain_reconciliation_custody_balance_minor{chain=\"stellar\",asset=\"XLM\"} 1004"
        ));
        assert!(output.contains(
            "chain_reconciliation_ledger_liability_minor{chain=\"base\",asset=\"USDC\"} 2100"
        ));
        assert!(
            output.contains(
                "chain_reconciliation_discrepancy_minor{chain=\"base\",asset=\"USDC\"} 100"
            )
        );
        // A later run for the same pair replaces the earlier snapshot.
        set_reconciliation_run("stellar", "XLM", 1_009, 1_009, 0);
        let output = render();
        assert!(
            output.contains(
                "chain_reconciliation_discrepancy_minor{chain=\"stellar\",asset=\"XLM\"} 0"
            )
        );
    }

    #[test]
    fn a_shortfall_discrepancy_renders_with_its_sign() {
        set_reconciliation_run("stellar", "USDC", 900, 1_000, -100);
        let output = render();
        assert!(output.contains(
            "chain_reconciliation_discrepancy_minor{chain=\"stellar\",asset=\"USDC\"} -100"
        ));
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
