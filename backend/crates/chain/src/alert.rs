//! Webhook alerts for reconciliation drift between custody and the ledger.
//!
//! PLAN.md requires that any drift between on-chain custody and the ledger
//! raises an alert immediately. The reconciliation worker
//! ([`crate::workers::reconcile`]) already persists every run in
//! `reconciliation_runs`; this module turns those results into operator
//! alerts delivered to a configurable webhook.
//!
//! The webhook payload is Slack- and Discord-compatible JSON: both render a
//! top-level `text` (Slack) or `content` (Discord) string, and both ignore the
//! extra structured fields machines can read.
//!
//! # Deduplication
//! The same alert is never delivered twice in a row. Each asset remembers the
//! breach it last alerted for (kind and discrepancy value). An unchanged breach
//! is suppressed; a changed discrepancy alerts again; a healthy run after a
//! breach delivers one recovery alert and clears the latch. A run that fails
//! twice consecutively alerts once, and only a later successful run re-arms
//! that latch.

use std::collections::HashMap;
use std::sync::atomic::Ordering;

use engipay_core::Asset;
use tokio::sync::Mutex;
use tracing::{error, warn};

use crate::metrics;
use crate::workers::reconcile::AssetReport;

/// Environment variable holding the shared webhook destination.
pub const WEBHOOK_URL_VAR: &str = "RECONCILIATION_WEBHOOK_URL";
/// Environment variable holding a shared alert threshold, used for assets
/// without their own `RECONCILE_ALERT_THRESHOLD_<SYMBOL>` variable.
pub const THRESHOLD_VAR: &str = "RECONCILE_ALERT_THRESHOLD";
/// Prefix of the per-asset alert threshold variables, e.g.
/// `RECONCILE_ALERT_THRESHOLD_USDC`.
const THRESHOLD_PREFIX: &str = "RECONCILE_ALERT_THRESHOLD_";
/// How many consecutive failed runs are tolerated before operators are told.
const FAILURE_ALERT_AFTER: u32 = 2;

/// Which side of the ledger the discrepancy fell on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Breach {
    /// Custody holds less than the ledger owes: funds are missing.
    Shortfall,
    /// Custody holds more than the tolerance allows: unprocessed deposits or
    /// an accounting error.
    Surplus,
}

impl Breach {
    const fn as_str(self) -> &'static str {
        match self {
            Breach::Shortfall => "custody_reconciliation_shortfall",
            Breach::Surplus => "custody_reconciliation_surplus",
        }
    }

    const fn noun(self) -> &'static str {
        match self {
            Breach::Shortfall => "shortfall",
            Breach::Surplus => "surplus",
        }
    }
}

/// What the alerter decided for one asset, given its previous latch state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    /// The breach is new or changed: deliver an alert for it.
    Send(Breach),
    /// The asset was breached and is now healthy: deliver a recovery alert.
    SendCleared,
    /// Nothing changed: stay quiet so operators are not spammed every run.
    Suppress,
}

/// Decides what to do for one asset. Pure so the deduplication rules are
/// testable without a webhook.
fn decide(last: Option<(Breach, i128)>, breach: Option<(Breach, i128)>) -> Action {
    match (last, breach) {
        (Some(previous), Some(current)) if previous == current => Action::Suppress,
        (Some(_), None) => Action::SendCleared,
        (_, Some(kind)) => Action::Send(kind),
        (None, None) => Action::Suppress,
    }
}

/// Failure-run latch state, guarded by its own lock so run outcomes never
/// contend with per-asset alert state.
#[derive(Debug, Default)]
struct FailureState {
    consecutive: u32,
    alerted: bool,
}

/// Delivers reconciliation alerts to a webhook, deduplicated per asset.
pub struct ReconciliationAlerter {
    webhook_url: Option<String>,
    http: reqwest::Client,
    /// Explicit per-asset thresholds in the asset's smallest unit. A
    /// discrepancy beyond the threshold alerts, on either side of zero.
    thresholds: HashMap<Asset, i128>,
    /// Shared surplus tolerance, used for assets without an explicit
    /// threshold. Shortfalls always alert.
    surplus_tolerance: i128,
    /// The breach each asset last alerted for: `asset -> (kind, discrepancy)`.
    latched: Mutex<HashMap<Asset, (Breach, i128)>>,
    failures: Mutex<FailureState>,
}

impl ReconciliationAlerter {
    /// Builds an alerter, optionally pointed at a webhook destination.
    pub fn new(webhook_url: Option<String>, surplus_tolerance: i128) -> Self {
        Self {
            webhook_url: webhook_url.filter(|url| !url.trim().is_empty()),
            http: reqwest::Client::new(),
            thresholds: HashMap::new(),
            surplus_tolerance,
            latched: Mutex::new(HashMap::new()),
            failures: Mutex::new(FailureState::default()),
        }
    }

    /// Reads the webhook destination and every per-asset threshold from the
    /// environment. Invalid threshold values are skipped with a warning rather
    /// than refusing to start: an unparseable threshold must not silence the
    /// shortfall alerts that always fire.
    pub fn from_env(surplus_tolerance: i128) -> Self {
        let mut alerter = Self::new(std::env::var(WEBHOOK_URL_VAR).ok(), surplus_tolerance);
        let shared = std::env::var(THRESHOLD_VAR)
            .ok()
            .filter(|value| !value.trim().is_empty());
        if let Some(shared) = shared {
            match shared.trim().parse::<i128>() {
                Ok(value) => {
                    for asset in Asset::ALL {
                        alerter.thresholds.insert(asset, value);
                    }
                }
                Err(_) => {
                    warn!(value = %shared, "{THRESHOLD_VAR} is not an integer; ignoring it");
                }
            }
        }
        for asset in Asset::ALL {
            let variable = format!("{THRESHOLD_PREFIX}{}", asset.symbol());
            let value = std::env::var(&variable)
                .ok()
                .filter(|value| !value.trim().is_empty());
            if let Some(value) = value {
                match value.trim().parse::<i128>() {
                    Ok(threshold) => {
                        alerter.thresholds.insert(asset, threshold);
                    }
                    Err(_) => {
                        warn!(
                            variable = %variable,
                            "per-asset reconciliation alert threshold is not an integer; ignoring it"
                        );
                    }
                }
            }
        }
        alerter
    }

    /// Sets one asset's alert threshold, in the asset's smallest unit.
    pub fn with_threshold(mut self, asset: Asset, threshold: i128) -> Self {
        self.thresholds.insert(asset, threshold);
        self
    }

    /// Whether the report breaches its alert threshold, and on which side.
    ///
    /// With an explicit per-asset threshold, a discrepancy whose magnitude
    /// exceeds it alerts on either side of zero. Without one, any shortfall
    /// alerts (PLAN.md: drift alerts immediately) and a surplus alerts only
    /// beyond the shared surplus tolerance, which is what the logs already did.
    fn breach_of(&self, report: &AssetReport) -> Option<Breach> {
        let kind = if report.discrepancy < 0 {
            Breach::Shortfall
        } else {
            Breach::Surplus
        };
        match self.thresholds.get(&report.asset) {
            Some(threshold) => {
                let magnitude = report.discrepancy.wrapping_abs();
                (magnitude > *threshold).then_some(kind)
            }
            None => match kind {
                Breach::Shortfall => Some(Breach::Shortfall),
                Breach::Surplus => {
                    (report.discrepancy > self.surplus_tolerance).then_some(Breach::Surplus)
                }
            },
        }
    }

    /// Evaluates every report against its latch and delivers at most one
    /// webhook payload per changed or cleared breach.
    pub async fn process(&self, reports: &[AssetReport]) {
        let mut latched = self.latched.lock().await;
        let mut deliveries = Vec::new();
        for report in reports {
            let breach = self
                .breach_of(report)
                .map(|kind| (kind, report.discrepancy));
            match decide(latched.get(&report.asset).copied(), breach) {
                Action::Send(kind) => {
                    error!(
                        asset = %report.asset,
                        chains = ?report.chains,
                        ledger_liability = %report.ledger_liability,
                        custody_balance = %report.custody_balance,
                        discrepancy = %report.discrepancy,
                        alert = kind.as_str(),
                        "RECONCILIATION: custody and ledger disagree — operator review required"
                    );
                    deliveries.push(breach_payload(kind, report));
                    latched.insert(report.asset, (kind, report.discrepancy));
                }
                Action::SendCleared => {
                    latched.remove(&report.asset);
                    deliveries.push(cleared_payload(report));
                }
                Action::Suppress => {}
            }
        }
        drop(latched);
        for payload in deliveries {
            self.deliver(payload).await;
        }
    }

    /// Records a failed reconciliation run. The second consecutive failure
    /// delivers one alert; further failures stay quiet until a successful run
    /// re-arms the latch.
    pub async fn note_run_failed(&self) {
        let mut failures = self.failures.lock().await;
        failures.consecutive = failures.consecutive.saturating_add(1);
        if failures.consecutive >= FAILURE_ALERT_AFTER && !failures.alerted {
            failures.alerted = true;
            let consecutive = failures.consecutive;
            drop(failures);
            error!(
                consecutive_failures = consecutive,
                alert = "reconciliation_run_failed",
                "RECONCILIATION: runs keep failing before any balance could be compared"
            );
            self.deliver(failure_payload(consecutive)).await;
        }
    }

    /// Records a successful reconciliation run and re-arms the failure latch.
    pub async fn note_run_succeeded(&self) {
        let mut failures = self.failures.lock().await;
        failures.consecutive = 0;
        failures.alerted = false;
    }

    /// Posts one payload to the webhook. Delivery failures are logged, never
    /// propagated: an unreachable webhook must not take the worker down.
    async fn deliver(&self, payload: serde_json::Value) {
        let Some(url) = &self.webhook_url else {
            warn!("{WEBHOOK_URL_VAR} is unset; reconciliation alert was logged but not delivered");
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
            Ok(_) => {
                metrics::RECONCILIATION_ALERTS_SENT.fetch_add(1, Ordering::Relaxed);
            }
            Err(error) => {
                warn!(%error, "could not deliver reconciliation alert webhook");
            }
        }
    }
}

fn breach_payload(kind: Breach, report: &AssetReport) -> serde_json::Value {
    let text = format!(
        "EngiPay reconciliation {}: {} discrepancy {} (ledger {}, custody {})",
        kind.noun(),
        report.asset.symbol(),
        report.discrepancy,
        report.ledger_liability,
        report.custody_balance,
    );
    webhook_payload(kind.as_str(), text, report)
}

fn cleared_payload(report: &AssetReport) -> serde_json::Value {
    let text = format!(
        "EngiPay reconciliation recovered: {} discrepancy cleared (ledger {}, custody {})",
        report.asset.symbol(),
        report.ledger_liability,
        report.custody_balance,
    );
    webhook_payload("custody_reconciliation_recovered", text, report)
}

fn failure_payload(consecutive_failures: u32) -> serde_json::Value {
    let text = format!(
        "EngiPay reconciliation failed {consecutive_failures} runs in a row; custody could not be compared with the ledger"
    );
    serde_json::json!({
        // Slack renders `text`; Discord renders `content`.
        "text": text,
        "content": text,
        "alert": "reconciliation_run_failed",
        "consecutive_failures": consecutive_failures,
    })
}

fn webhook_payload(alert: &str, text: String, report: &AssetReport) -> serde_json::Value {
    serde_json::json!({
        // Slack renders `text`; Discord renders `content`.
        "text": text,
        "content": text,
        "alert": alert,
        "asset": report.asset.symbol(),
        "chains": report.chains,
        "ledger_liability_minor": report.ledger_liability.to_string(),
        "custody_balance_minor": report.custody_balance.to_string(),
        "discrepancy_minor": report.discrepancy.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn report(asset: Asset, ledger_liability: i128, custody_balance: i128) -> AssetReport {
        AssetReport {
            asset,
            ledger_liability,
            custody_balance,
            discrepancy: custody_balance.wrapping_sub(ledger_liability),
            chains: vec!["stellar"],
        }
    }

    #[test]
    fn unchanged_breaches_are_suppressed_until_they_change_or_clear() {
        let shortfall = Some((Breach::Shortfall, -100));
        assert_eq!(decide(None, shortfall), Action::Send(Breach::Shortfall));
        assert_eq!(decide(shortfall, shortfall), Action::Suppress);
        // A different discrepancy value is a new alert.
        assert_eq!(
            decide(shortfall, Some((Breach::Shortfall, -150))),
            Action::Send(Breach::Shortfall)
        );
        // So is a breach moving to the other side of zero.
        assert_eq!(
            decide(shortfall, Some((Breach::Surplus, 40))),
            Action::Send(Breach::Surplus)
        );
        assert_eq!(decide(shortfall, None), Action::SendCleared);
        assert_eq!(decide(None, None), Action::Suppress);
    }

    #[test]
    fn any_shortfall_alerts_and_surplus_needs_the_tolerance() {
        let alerter = ReconciliationAlerter::new(None, 1_000);
        assert_eq!(
            alerter.breach_of(&report(Asset::Xlm, 1_000, 999)),
            Some(Breach::Shortfall)
        );
        assert_eq!(alerter.breach_of(&report(Asset::Xlm, 1_000, 1_050)), None);
        assert_eq!(
            alerter.breach_of(&report(Asset::Xlm, 1_000, 2_050)),
            Some(Breach::Surplus)
        );
    }

    #[test]
    fn an_explicit_threshold_governs_both_sides_of_zero() {
        let alerter = ReconciliationAlerter::new(None, 0).with_threshold(Asset::Usdc, 10);
        assert_eq!(alerter.breach_of(&report(Asset::Usdc, 100, 109)), None);
        assert_eq!(
            alerter.breach_of(&report(Asset::Usdc, 100, 111)),
            Some(Breach::Surplus)
        );
        assert_eq!(
            alerter.breach_of(&report(Asset::Usdc, 100, 89)),
            Some(Breach::Shortfall)
        );
        // Assets without an explicit threshold keep the default rules.
        assert_eq!(
            alerter.breach_of(&report(Asset::Xlm, 100, 99)),
            Some(Breach::Shortfall)
        );
    }

    #[test]
    fn payloads_are_slack_and_discord_compatible() {
        let payload = breach_payload(Breach::Shortfall, &report(Asset::Usdc, 1_000, 900));
        assert_eq!(payload["alert"], "custody_reconciliation_shortfall");
        assert_eq!(payload["asset"], "USDC");
        assert_eq!(payload["chains"][0], "stellar");
        assert_eq!(payload["discrepancy_minor"], "-100");
        // Both renderers read a plain string field and ignore the rest.
        assert!(payload["text"].is_string());
        assert!(payload["content"].is_string());
        assert_eq!(payload["text"], payload["content"]);

        let cleared = cleared_payload(&report(Asset::Usdc, 1_000, 1_000));
        assert_eq!(cleared["alert"], "custody_reconciliation_recovered");
        assert_eq!(cleared["text"], cleared["content"]);

        let failure = failure_payload(2);
        assert_eq!(failure["alert"], "reconciliation_run_failed");
        assert_eq!(failure["consecutive_failures"], 2);
    }

    #[tokio::test]
    async fn a_forced_discrepancy_sends_exactly_one_alert() {
        let server = MockServer::start().await;
        let shortfall = Mock::given(method("POST"))
            .and(path("/"))
            .and(body_string_contains("custody_reconciliation_shortfall"))
            .respond_with(ResponseTemplate::new(200))
            .expect(2)
            .mount(&server)
            .await;
        let recovered = Mock::given(method("POST"))
            .and(path("/"))
            .and(body_string_contains("custody_reconciliation_recovered"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let failures = Mock::given(method("POST"))
            .and(path("/"))
            .and(body_string_contains("reconciliation_run_failed"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;

        let alerter = ReconciliationAlerter::new(Some(server.uri()), 0);
        let forced = report(Asset::Usdc, 1_000, 900);
        // Three runs with the same forced discrepancy: one alert only.
        alerter.process(&[forced]).await;
        alerter.process(&[forced]).await;
        alerter.process(&[forced]).await;
        // The next healthy run clears the latch with one recovery alert.
        alerter.process(&[report(Asset::Usdc, 1_000, 1_000)]).await;
        // A changed discrepancy alerts again, exactly once more.
        alerter.process(&[report(Asset::Usdc, 1_000, 950)]).await;
        alerter.process(&[report(Asset::Usdc, 1_000, 950)]).await;

        shortfall.assert().await;
        recovered.assert().await;
        failures.assert().await;
    }

    #[tokio::test]
    async fn two_consecutive_failed_runs_alert_once_until_a_success() {
        let server = MockServer::start().await;
        let failures = Mock::given(method("POST"))
            .and(path("/"))
            .and(body_string_contains("reconciliation_run_failed"))
            .respond_with(ResponseTemplate::new(200))
            .expect(2)
            .mount(&server)
            .await;

        let alerter = ReconciliationAlerter::new(Some(server.uri()), 0);
        alerter.note_run_failed().await;
        alerter.note_run_failed().await;
        alerter.note_run_failed().await;
        // A healthy run re-arms the latch, so a fresh double failure alerts again.
        alerter.note_run_succeeded().await;
        alerter.note_run_failed().await;
        alerter.note_run_failed().await;

        failures.assert().await;
    }
}
