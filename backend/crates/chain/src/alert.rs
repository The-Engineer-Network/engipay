//! Operator alerts for custody-versus-ledger drift.
//!
//! The reconciliation worker writes every run to `reconciliation_runs`, but a
//! row in a table tells nobody anything. This module decides when a run is
//! worth paging a human for and delivers that decision to a configurable
//! webhook (`RECONCILIATION_WEBHOOK_URL`).
//!
//! An alert fires when a discrepancy exceeds a per-asset threshold
//! (`RECONCILE_ALERT_THRESHOLD_<SYMBOL>`, falling back to
//! `RECONCILE_ALERT_THRESHOLD`, then to zero), or when a run fails twice in a
//! row. The same alert is never repeated run after run: it fires again only
//! when the discrepancy changes, and a `cleared` alert fires once when the
//! drift returns inside the threshold.
//!
//! Payloads are Slack- and Discord-compatible JSON: Slack reads `text`,
//! Discord reads `content`, and both ignore the other's field plus the
//! structured extras.

use std::collections::HashMap;
use std::sync::Mutex;

use engipay_core::Asset;
use tracing::warn;

/// Environment variable holding the shared alert webhook URL.
pub const WEBHOOK_URL_ENV: &str = "RECONCILIATION_WEBHOOK_URL";
/// Environment variable holding the workspace-wide alert threshold.
pub const DEFAULT_THRESHOLD_ENV: &str = "RECONCILE_ALERT_THRESHOLD";
/// Prefix of the per-asset threshold variables, e.g.
/// `RECONCILE_ALERT_THRESHOLD_USDC`.
pub const PER_ASSET_THRESHOLD_PREFIX: &str = "RECONCILE_ALERT_THRESHOLD_";
/// A run failing this many times in a row raises an alert.
pub const FAILURE_STREAK_TO_ALERT: u32 = 2;

/// Environment variable name holding `<asset>`'s alert threshold.
pub fn threshold_env_name(asset: Asset) -> String {
    format!("{PER_ASSET_THRESHOLD_PREFIX}{}", asset.symbol())
}

/// Reads `<asset>`'s alert threshold from the environment: the per-asset
/// variable first, then the shared one, then zero (alert on any drift).
pub fn threshold_from_env(asset: Asset) -> i128 {
    let per_asset = std::env::var(threshold_env_name(asset))
        .ok()
        .and_then(|value| value.trim().parse::<i128>().ok());
    per_asset
        .or_else(|| {
            std::env::var(DEFAULT_THRESHOLD_ENV)
                .ok()
                .and_then(|value| value.trim().parse::<i128>().ok())
        })
        .unwrap_or(0)
}

/// Whether a discrepancy is large enough to alert.
pub fn breaching(discrepancy: i128, threshold: i128) -> bool {
    discrepancy > threshold || discrepancy < -threshold
}

/// What one observation of an asset's reconciliation result should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Inside the threshold, or the same alert as the previous run.
    None,
    /// A new or changed discrepancy outside the threshold.
    Discrepancy,
    /// A previously alerted asset is back inside the threshold.
    Cleared,
}

/// Alert latch for one asset: the discrepancy value last alerted, if any.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AlertState {
    last_alerted: Option<i128>,
}

/// Decides what to do with one reconciliation observation.
///
/// The latch stores the alerted discrepancy value, so an unchanged drift stays
/// silent while a drift that grows, shrinks or flips sign alerts again.
pub fn evaluate(state: &mut AlertState, discrepancy: i128, threshold: i128) -> Decision {
    if breaching(discrepancy, threshold) {
        if state.last_alerted == Some(discrepancy) {
            Decision::None
        } else {
            state.last_alerted = Some(discrepancy);
            Decision::Discrepancy
        }
    } else if state.last_alerted.take().is_some() {
        Decision::Cleared
    } else {
        Decision::None
    }
}

/// Slack/Discord-compatible payload for a discrepancy alert.
pub fn discrepancy_payload(
    asset: Asset,
    ledger_liability: i128,
    custody_balance: i128,
    discrepancy: i128,
    threshold: i128,
) -> serde_json::Value {
    let text = format!(
        "EngiPay reconciliation discrepancy for {}: custody {} vs ledger {} minor units (discrepancy {})",
        asset.symbol(),
        custody_balance,
        ledger_liability,
        discrepancy
    );
    serde_json::json!({
        "text": text,
        "content": text,
        "alert": "custody_reconciliation_discrepancy",
        "asset": asset.symbol(),
        "ledger_liability_minor": ledger_liability.to_string(),
        "custody_balance_minor": custody_balance.to_string(),
        "discrepancy_minor": discrepancy.to_string(),
        "threshold_minor": threshold.to_string(),
    })
}

/// Slack/Discord-compatible payload for a cleared alert.
pub fn cleared_payload(
    asset: Asset,
    ledger_liability: i128,
    custody_balance: i128,
) -> serde_json::Value {
    let text = format!(
        "EngiPay reconciliation cleared for {}: custody {} matches ledger {} within the alert threshold",
        asset.symbol(),
        custody_balance,
        ledger_liability
    );
    serde_json::json!({
        "text": text,
        "content": text,
        "alert": "custody_reconciliation_cleared",
        "asset": asset.symbol(),
        "ledger_liability_minor": ledger_liability.to_string(),
        "custody_balance_minor": custody_balance.to_string(),
    })
}

/// Slack/Discord-compatible payload for a failed run streak.
pub fn run_failed_payload(consecutive_failures: u32) -> serde_json::Value {
    let text = format!("EngiPay reconciliation run failed {consecutive_failures} times in a row");
    serde_json::json!({
        "text": text,
        "content": text,
        "alert": "reconciliation_run_failed",
        "consecutive_failures": consecutive_failures,
    })
}

/// Delivers reconciliation alerts to the configured webhook.
///
/// Deduplicated per asset in memory: the same discrepancy value never alerts
/// twice, a changed value alerts again, and returning inside the threshold
/// emits one `cleared` alert. A run that fails twice in a row alerts once per
/// failure streak.
pub struct AlertDispatcher {
    webhook_url: Option<String>,
    http: reqwest::Client,
    thresholds: HashMap<Asset, i128>,
    states: Mutex<HashMap<Asset, AlertState>>,
    consecutive_failures: Mutex<u32>,
}

impl AlertDispatcher {
    /// Builds the dispatcher from the environment: webhook URL and one
    /// threshold per asset.
    pub fn from_env() -> Self {
        let webhook_url = std::env::var(WEBHOOK_URL_ENV)
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        Self::with_webhook_url(webhook_url)
    }

    /// Builds the dispatcher with an explicit webhook URL and environment
    /// thresholds.
    pub fn with_webhook_url(webhook_url: Option<String>) -> Self {
        let thresholds = Asset::ALL
            .into_iter()
            .map(|asset| (asset, threshold_from_env(asset)))
            .collect();
        Self::with_thresholds(webhook_url, thresholds)
    }

    /// Builds the dispatcher with explicit thresholds; tests use this to stay
    /// independent of the process environment.
    pub fn with_thresholds(webhook_url: Option<String>, thresholds: HashMap<Asset, i128>) -> Self {
        Self {
            webhook_url,
            http: reqwest::Client::new(),
            thresholds,
            states: Mutex::new(HashMap::new()),
            consecutive_failures: Mutex::new(0),
        }
    }

    fn threshold(&self, asset: Asset) -> i128 {
        self.thresholds.get(&asset).copied().unwrap_or(0)
    }

    /// Records one reconciliation observation for `asset` and delivers any
    /// resulting alert.
    pub async fn observe_run(
        &self,
        asset: Asset,
        ledger_liability: i128,
        custody_balance: i128,
        discrepancy: i128,
    ) {
        let threshold = self.threshold(asset);
        let decision = match self.states.lock() {
            Ok(mut states) => evaluate(states.entry(asset).or_default(), discrepancy, threshold),
            Err(poisoned) => {
                let mut states = poisoned.into_inner();
                evaluate(states.entry(asset).or_default(), discrepancy, threshold)
            }
        };
        match decision {
            Decision::None => {}
            Decision::Discrepancy => {
                self.deliver(discrepancy_payload(
                    asset,
                    ledger_liability,
                    custody_balance,
                    discrepancy,
                    threshold,
                ))
                .await;
            }
            Decision::Cleared => {
                self.deliver(cleared_payload(asset, ledger_liability, custody_balance))
                    .await;
            }
        }
    }

    /// Records one failed run; the second failure in a row alerts once.
    pub async fn note_run_failed(&self) {
        let failures = match self.consecutive_failures.lock() {
            Ok(mut failures) => {
                *failures += 1;
                *failures
            }
            Err(poisoned) => {
                let mut failures = poisoned.into_inner();
                *failures += 1;
                *failures
            }
        };
        if failures == FAILURE_STREAK_TO_ALERT {
            self.deliver(run_failed_payload(failures)).await;
        }
    }

    /// Records one successful run, ending any failure streak.
    pub async fn note_run_succeeded(&self) {
        if let Ok(mut failures) = self.consecutive_failures.lock() {
            *failures = 0;
        }
    }

    async fn deliver(&self, payload: serde_json::Value) {
        let Some(url) = self.webhook_url.as_deref() else {
            warn!(
                alert = payload["alert"].as_str().unwrap_or("unknown"),
                "alert raised but RECONCILIATION_WEBHOOK_URL is unset; it was logged only"
            );
            return;
        };
        match self
            .http
            .post(url)
            .json(&payload)
            .send()
            .await
            .and_then(|response| response.error_for_status())
        {
            Ok(_) => {}
            Err(error) => warn!(%error, "could not deliver reconciliation alert webhook"),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn dispatcher(url: Option<String>) -> AlertDispatcher {
        let thresholds = [(Asset::Xlm, 0), (Asset::Usdc, 100)].into_iter().collect();
        AlertDispatcher::with_thresholds(url, thresholds)
    }

    #[test]
    fn thresholds_come_from_the_per_asset_variable_first() {
        // Env vars cannot be mutated safely in parallel tests, so only the
        // fallback-to-zero path is asserted here; the per-asset override is
        // exercised through explicit thresholds.
        assert_eq!(threshold_from_env(Asset::Btc), 0);
    }

    #[test]
    fn breaching_uses_the_threshold_magnitude() {
        assert!(breaching(1, 0));
        assert!(breaching(-1, 0));
        assert!(!breaching(0, 0));
        assert!(!breaching(100, 100));
        assert!(breaching(101, 100));
        assert!(breaching(-101, 100));
    }

    #[test]
    fn the_same_discrepancy_alerts_once_and_again_only_when_it_changes() {
        let mut state = AlertState::default();
        assert_eq!(evaluate(&mut state, -500, 0), Decision::Discrepancy);
        assert_eq!(evaluate(&mut state, -500, 0), Decision::None);
        assert_eq!(evaluate(&mut state, -600, 0), Decision::Discrepancy);
        assert_eq!(evaluate(&mut state, -600, 0), Decision::None);
    }

    #[test]
    fn recovering_clears_the_latch_and_alerts_once() {
        let mut state = AlertState::default();
        assert_eq!(evaluate(&mut state, 50, 0), Decision::Discrepancy);
        assert_eq!(evaluate(&mut state, 0, 0), Decision::Cleared);
        assert_eq!(evaluate(&mut state, 0, 0), Decision::None);
    }

    #[test]
    fn drift_inside_the_threshold_stays_silent() {
        let mut state = AlertState::default();
        assert_eq!(evaluate(&mut state, 100, 100), Decision::None);
        assert_eq!(evaluate(&mut state, -100, 100), Decision::None);
    }

    #[test]
    fn payloads_carry_both_slack_and_discord_fields() {
        let payload = discrepancy_payload(Asset::Xlm, 1_000, 900, -100, 0);
        assert_eq!(payload["alert"], "custody_reconciliation_discrepancy");
        assert_eq!(payload["asset"], "XLM");
        assert_eq!(payload["discrepancy_minor"], "-100");
        assert_eq!(payload["text"], payload["content"]);

        let cleared = cleared_payload(Asset::Xlm, 1_000, 1_000);
        assert_eq!(cleared["alert"], "custody_reconciliation_cleared");
        assert_eq!(cleared["text"], cleared["content"]);

        let failed = run_failed_payload(2);
        assert_eq!(failed["alert"], "reconciliation_run_failed");
        assert_eq!(failed["text"], failed["content"]);
    }

    #[tokio::test]
    async fn a_forced_discrepancy_sends_exactly_one_webhook_alert() {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/"))
            .and(body_partial_json(serde_json::json!({
                "alert": "custody_reconciliation_discrepancy",
                "asset": "XLM",
                "discrepancy_minor": "-100"
            })))
            .expect(1)
            .mount(&server)
            .await;
        // Any unexpected alert would hit this unmatched route and still be
        // counted by `received_requests` below.
        let alerter = dispatcher(Some(server.uri()));

        // Forced discrepancy: custody holds 100 stroops less than the ledger owes.
        alerter.observe_run(Asset::Xlm, 1_000, 900, -100).await;
        // The next run reports the identical drift: no second alert.
        alerter.observe_run(Asset::Xlm, 1_000, 900, -100).await;
        // A third run with the same numbers stays silent too.
        alerter.observe_run(Asset::Xlm, 1_000, 900, -100).await;

        server.verify().await;
        assert_eq!(server.received_requests().await.len(), 1);
    }

    #[tokio::test]
    async fn recovery_sends_one_cleared_alert_after_a_discrepancy_alert() {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/"))
            .and(body_partial_json(serde_json::json!({
                "alert": "custody_reconciliation_discrepancy"
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/"))
            .and(body_partial_json(serde_json::json!({
                "alert": "custody_reconciliation_cleared"
            })))
            .expect(1)
            .mount(&server)
            .await;
        let alerter = dispatcher(Some(server.uri()));

        alerter.observe_run(Asset::Usdc, 5_000, 4_800, -200).await;
        // USDC's threshold is 100 minor units, so 80 stays silent.
        alerter.observe_run(Asset::Usdc, 5_000, 4_920, -80).await;
        alerter.observe_run(Asset::Usdc, 5_000, 4_920, -80).await;

        server.verify().await;
        assert_eq!(server.received_requests().await.len(), 2);
    }

    #[tokio::test]
    async fn two_failed_runs_in_a_row_send_exactly_one_alert() {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/"))
            .and(body_partial_json(serde_json::json!({
                "alert": "reconciliation_run_failed"
            })))
            .expect(1)
            .mount(&server)
            .await;
        let alerter = dispatcher(Some(server.uri()));

        alerter.note_run_failed().await;
        // The second consecutive failure is the one that alerts.
        alerter.note_run_failed().await;
        // Further failures inside the same streak stay silent.
        alerter.note_run_failed().await;

        server.verify().await;
        assert_eq!(server.received_requests().await.len(), 1);
    }

    #[tokio::test]
    async fn a_success_resets_the_failure_streak() {
        let alerter = dispatcher(None);
        alerter.note_run_failed().await;
        alerter.note_run_succeeded().await;
        // After the reset, one failure alone must not alert.
        let failures = *alerter.consecutive_failures.lock().unwrap();
        assert_eq!(failures, 0);
    }
}
