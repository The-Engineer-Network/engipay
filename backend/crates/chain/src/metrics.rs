//! Prometheus-format metrics for the chain service.
//!
//! Each metric is a global atomic counter or gauge so handlers and the watcher
//! loop can update them without holding a lock, and the `/metrics` handler
//! reads them in a single pass.

use std::sync::atomic::{AtomicU64, Ordering};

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

// ── Treasury rebalance metrics ────────────────────────────────────────────────

/// Current USDC balance held by the Base treasury hot wallet (in micro-USDC).
pub static TREASURY_USDC_BASE: AtomicU64 = AtomicU64::new(0);

/// Current USDC balance held by the Stellar treasury hot wallet (in micro-USDC).
pub static TREASURY_USDC_STELLAR: AtomicU64 = AtomicU64::new(0);

/// Total rebalance requests created by the rebalancer since start.
pub static REBALANCE_REQUESTS_CREATED: AtomicU64 = AtomicU64::new(0);

/// Total rebalance requests approved by an operator since start.
pub static REBALANCE_REQUESTS_APPROVED: AtomicU64 = AtomicU64::new(0);

/// Total rebalance transfers completed since start.
pub static REBALANCE_COMPLETED: AtomicU64 = AtomicU64::new(0);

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

    write_gauge(
        &mut out,
        "chain_treasury_usdc_balance",
        "Current USDC balance of the treasury hot wallet per network (micro-USDC).",
        &[
            ("base", TREASURY_USDC_BASE.load(Relaxed)),
            ("stellar", TREASURY_USDC_STELLAR.load(Relaxed)),
        ],
    );

    write_counter(
        &mut out,
        "chain_rebalance_requests_total",
        "Rebalance requests split by lifecycle stage.",
        &[
            ("created", REBALANCE_REQUESTS_CREATED.load(Relaxed)),
            ("approved", REBALANCE_REQUESTS_APPROVED.load(Relaxed)),
            ("completed", REBALANCE_COMPLETED.load(Relaxed)),
        ],
    );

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
    fn rebalance_metrics_are_rendered() {
        let output = render();
        assert!(output.contains("chain_treasury_usdc_balance"));
        assert!(output.contains("chain_treasury_usdc_balance{route=\"base\"}"));
        assert!(output.contains("chain_treasury_usdc_balance{route=\"stellar\"}"));
        assert!(output.contains("chain_rebalance_requests_total"));
        assert!(output.contains("chain_rebalance_requests_total{route=\"created\"}"));
        assert!(output.contains("chain_rebalance_requests_total{route=\"approved\"}"));
        assert!(output.contains("chain_rebalance_requests_total{route=\"completed\"}"));
    }

    #[test]
    fn rebalance_counter_increments_are_visible_in_render() {
        let before = REBALANCE_REQUESTS_CREATED.load(Ordering::Relaxed);
        REBALANCE_REQUESTS_CREATED.fetch_add(1, Ordering::Relaxed);
        let after = REBALANCE_REQUESTS_CREATED.load(Ordering::Relaxed);
        assert_eq!(after, before + 1, "counter must increment");

        let output = render();
        assert!(
            output.contains(&format!(
                "chain_rebalance_requests_total{{route=\"created\"}} {after}"
            )),
            "rendered output must reflect incremented rebalance counter"
        );

        REBALANCE_REQUESTS_CREATED.fetch_sub(1, Ordering::Relaxed);
    }

    #[test]
    fn treasury_balance_gauge_is_visible_in_render() {
        TREASURY_USDC_BASE.store(1_234_567, Ordering::Relaxed);
        let output = render();
        assert!(
            output.contains("chain_treasury_usdc_balance{route=\"base\"} 1234567"),
            "rendered output must reflect treasury balance gauge"
        );
        TREASURY_USDC_BASE.store(0, Ordering::Relaxed);
    }
}
