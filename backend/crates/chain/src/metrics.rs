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

// ── Worker health metrics ─────────────────────────────────────────────────────

/// Per-loop health snapshot: last successful tick (unix seconds) and current lag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoopHealth {
    /// Unix timestamp (seconds) of the last successful tick, or 0 if never ticked.
    pub last_tick_secs: u64,
    /// Current lag (ledger/block height behind tip) reported by the loop.
    pub lag: u64,
}

static LOOP_HEALTH: LazyLock<Mutex<BTreeMap<String, LoopHealth>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// Records a successful tick for `loop_name` at `last_tick_secs` with `lag`.
pub fn record_loop_tick(loop_name: &str, last_tick_secs: u64, lag: u64) {
    if let Ok(mut health) = LOOP_HEALTH.lock() {
        health.insert(
            loop_name.to_owned(),
            LoopHealth {
                last_tick_secs,
                lag,
            },
        );
    }
}

/// Returns a snapshot of all recorded loop health entries.
pub fn loop_health_snapshot() -> BTreeMap<String, LoopHealth> {
    LOOP_HEALTH
        .lock()
        .map(|health| health.clone())
        .unwrap_or_default()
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

    if let Ok(health) = LOOP_HEALTH.lock() {
        out.push_str("# HELP chain_worker_last_tick_seconds Unix timestamp of the last successful tick for each chain worker loop.\n");
        out.push_str("# TYPE chain_worker_last_tick_seconds gauge\n");
        for (loop_name, entry) in health.iter() {
            out.push_str(&format!(
                "chain_worker_last_tick_seconds{{loop=\"{loop_name}\"}} {}\n",
                entry.last_tick_secs
            ));
        }

        out.push_str("# HELP chain_worker_lag Current lag (ledger/block height behind tip) for each chain worker loop.\n");
        out.push_str("# TYPE chain_worker_lag gauge\n");
        for (loop_name, entry) in health.iter() {
            out.push_str(&format!(
                "chain_worker_lag{{loop=\"{loop_name}\"}} {}\n",
                entry.lag
            ));
        }
    }

    if let Ok(balances) = HOT_WALLET_BALANCES.lock() {
        out.push_str("# HELP chain_hot_wallet_balance_minor Current hot-wallet balance in the asset's smallest unit.\n");
        out.push_str("# TYPE chain_hot_wallet_balance_minor gauge\n");
        for ((chain, asset), value) in balances.iter() {
            out.push_str(&format!(
                "chain_hot_wallet_balance_minor{{chain=\"{chain}\",asset=\"{asset}\"}} {value}\n"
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

    #[test]
    fn loop_health_is_rendered() {
        record_loop_tick("test_loop", 1_700_000_000, 42);
        let output = render();
        assert!(output.contains("chain_worker_last_tick_seconds{loop=\"test_loop\"} 1700000000"));
        assert!(output.contains("chain_worker_lag{loop=\"test_loop\"} 42"));
    }
}
