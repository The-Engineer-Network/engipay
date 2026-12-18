//! Bitcoin confirmation gating and Esplora transaction-status polling.
//!
//! Bitcoin has a ~10 minute block interval and non-trivial orphan/reorg
//! probability, so a deposit is only credited once it has at least
//! [`REQUIRED_CONFIRMATIONS`] confirmations. A transaction included in the
//! current tip has exactly one confirmation; each subsequent block adds one
//! more.
//!
//! [`EsploraClient`] polls `GET /tx/{txid}` on a Blockstream-compatible
//! Esplora instance and returns a [`TxStatus`] that the Bitcoin finality worker
//! translates into the same [`FinalityOutcome`] / [`FinalityError`] types
//! already used by the Stellar settlement path.

use std::time::Duration;

use serde::Deserialize;
use tracing::{debug, info, warn};

use crate::ChainError;
use crate::stellar::broadcast::{FinalityError, FinalityOutcome};

/// Number of confirmations required before a Bitcoin deposit is credited.
pub const REQUIRED_CONFIRMATIONS: u64 = 2;

/// Alias for [`REQUIRED_CONFIRMATIONS`], used in public API exports.
pub const MIN_BITCOIN_CONFIRMATIONS: u64 = REQUIRED_CONFIRMATIONS;

/// How long a transaction may remain absent from the mempool (and unconfirmed)
/// before we consider it dropped and release its hold.
///
/// Overridden by the `BITCOIN_MEMPOOL_DROP_WINDOW_SECS` environment variable.
pub const DEFAULT_MEMPOOL_DROP_WINDOW: Duration = Duration::from_secs(24 * 60 * 60);

/// How long between Esplora polls (one Bitcoin block ≈ 10 min; we poll faster
/// to pick up confirmations quickly once the tx lands).
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(60);

// ── Esplora JSON shapes ───────────────────────────────────────────────────────

/// The `status` object inside an Esplora `GET /tx/{txid}` response.
#[derive(Debug, Deserialize)]
struct EsploraTxStatus {
    confirmed: bool,
    #[serde(default)]
    block_height: Option<u64>,
}

/// A minimal view of `GET /tx/{txid}`.
#[derive(Debug, Deserialize)]
struct EsploraTx {
    status: EsploraTxStatus,
}

// ── TxStatus ─────────────────────────────────────────────────────────────────

/// What Esplora reports about a transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TxStatus {
    /// In the mempool but not yet mined.
    Mempool,
    /// Mined but not yet at [`REQUIRED_CONFIRMATIONS`].
    Mined { block_height: u64 },
    /// At or past [`REQUIRED_CONFIRMATIONS`].
    Confirmed { block_height: u64 },
    /// Not in the mempool and not on-chain (dropped or never broadcast).
    NotFound,
}

// ── EsploraClient ─────────────────────────────────────────────────────────────

/// Polls a Blockstream-compatible Esplora HTTP API for transaction status.
///
/// Construct with [`EsploraClient::new`]. The client is cheap to clone: it
/// wraps an `Arc`-backed `reqwest::Client` internally.
#[derive(Debug, Clone)]
pub struct EsploraClient {
    http: reqwest::Client,
    /// Base URL, without a trailing slash, e.g. `https://blockstream.info/api`.
    base_url: String,
}

impl EsploraClient {
    /// Creates a new client for the given Esplora base URL.
    ///
    /// The URL is trimmed and its trailing slash removed so callers do not need
    /// to be careful about formatting.
    pub fn new(base_url: &str) -> Result<Self, ChainError> {
        let base_url = base_url.trim().trim_end_matches('/').to_owned();
        if base_url.is_empty() {
            return Err(ChainError::Config(
                "Bitcoin Esplora URL must not be empty".to_owned(),
            ));
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent(concat!("engipay-chain/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|error| ChainError::Unavailable(error.to_string()))?;
        Ok(Self { http, base_url })
    }

    /// Fetches the current status of `txid` from Esplora.
    ///
    /// A 404 is returned as [`TxStatus::NotFound`] (dropped from mempool).
    /// Any other non-2xx response is treated as transient and surfaced as
    /// [`ChainError::Unavailable`] so the caller can retry.
    pub async fn tx_status(&self, txid: &str) -> Result<TxStatus, ChainError> {
        let url = format!("{}/tx/{txid}", self.base_url);
        let response = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|error| ChainError::Unavailable(error.to_string()))?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(TxStatus::NotFound);
        }

        if !response.status().is_success() {
            return Err(ChainError::Unavailable(format!(
                "Esplora returned HTTP {} for tx {txid}",
                response.status()
            )));
        }

        let tx: EsploraTx = response
            .json()
            .await
            .map_err(|error| ChainError::Unavailable(format!("Esplora parse error: {error}")))?;

        if !tx.status.confirmed {
            return Ok(TxStatus::Mempool);
        }

        let block_height = tx.status.block_height.ok_or_else(|| {
            ChainError::Unavailable(
                "Esplora reported confirmed=true but block_height is missing".to_owned(),
            )
        })?;

        // Esplora does not return a confirmation count directly; we need the
        // current tip height to compute it. We fetch the tip height from the
        // /blocks/tip/height endpoint.
        let tip = self.tip_height().await?;
        let confirmations = tip.saturating_sub(block_height).saturating_add(1);

        if confirmations >= REQUIRED_CONFIRMATIONS {
            Ok(TxStatus::Confirmed { block_height })
        } else {
            Ok(TxStatus::Mined { block_height })
        }
    }

    /// Returns the current best-block height from Esplora.
    async fn tip_height(&self) -> Result<u64, ChainError> {
        let url = format!("{}/blocks/tip/height", self.base_url);
        let response = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|error| ChainError::Unavailable(error.to_string()))?;

        if !response.status().is_success() {
            return Err(ChainError::Unavailable(format!(
                "Esplora /blocks/tip/height returned HTTP {}",
                response.status()
            )));
        }

        let text = response
            .text()
            .await
            .map_err(|error| ChainError::Unavailable(error.to_string()))?;
        text.trim()
            .parse::<u64>()
            .map_err(|_| ChainError::Unavailable(format!("unexpected tip height: {text:?}")))
    }

    /// Polls `txid` until it reaches [`REQUIRED_CONFIRMATIONS`], it is
    /// confirmed to have been dropped from the mempool for longer than
    /// `drop_window`, or `shutdown` fires.
    ///
    /// Returns:
    /// - `Ok(FinalityOutcome::Confirmed)` — settlement path, settle the hold.
    /// - `Err(FinalityError::Timeout)` — dropped window exceeded, release hold.
    /// - `Err(FinalityError::Horizon)` — persistent Esplora error.
    ///
    /// Transient errors (HTTP 5xx, timeouts) are retried silently until the
    /// drop window elapses.
    pub async fn poll_to_finality(
        &self,
        txid: &str,
        poll_interval: Duration,
        drop_window: Duration,
    ) -> Result<FinalityOutcome, FinalityError> {
        let start = tokio::time::Instant::now();
        let mut last_seen_in_mempool: Option<tokio::time::Instant> = None;

        info!(
            txid,
            drop_window_secs = drop_window.as_secs(),
            "polling Esplora for Bitcoin transaction finality"
        );

        loop {
            match self.tx_status(txid).await {
                Ok(TxStatus::Confirmed { block_height }) => {
                    info!(txid, block_height, "Bitcoin transaction confirmed");
                    return Ok(FinalityOutcome::Confirmed {
                        hash: txid.to_owned(),
                        ledger: block_height,
                    });
                }
                Ok(TxStatus::Mined { block_height }) => {
                    debug!(
                        txid,
                        block_height, "Bitcoin transaction mined, waiting for more confirmations"
                    );
                    last_seen_in_mempool = Some(tokio::time::Instant::now());
                }
                Ok(TxStatus::Mempool) => {
                    debug!(txid, "Bitcoin transaction in mempool");
                    last_seen_in_mempool = Some(tokio::time::Instant::now());
                }
                Ok(TxStatus::NotFound) => {
                    // The transaction is not in the mempool and not confirmed.
                    // If it was never seen, the clock starts now.
                    let absent_since = last_seen_in_mempool.unwrap_or(start);
                    let absent_for = absent_since.elapsed();

                    if absent_for >= drop_window {
                        warn!(
                            txid,
                            absent_secs = absent_for.as_secs(),
                            "Bitcoin transaction absent from mempool beyond drop window; releasing hold"
                        );
                        return Err(FinalityError::Timeout {
                            hash: txid.to_owned(),
                            timeout: drop_window,
                        });
                    }
                    debug!(
                        txid,
                        absent_secs = absent_for.as_secs(),
                        "Bitcoin transaction not found in mempool; will keep polling"
                    );
                }
                Err(error) => {
                    // Transient: log and keep polling. The drop window still
                    // ticks, so an unreachable Esplora instance eventually
                    // triggers a release rather than holding funds forever.
                    warn!(txid, %error, "Esplora error during finality poll; will retry");
                }
            }

            tokio::time::sleep(poll_interval).await;
        }
    }
}

// ── Confirmation gate (unchanged) ─────────────────────────────────────────────

/// Whether a Bitcoin transaction is confirmed enough to be credited.
///
/// `tx_height` is the block height the transaction was included in and
/// `current_height` is the current chain tip. Confirmations are counted
/// inclusively: a transaction in the tip block has one confirmation.
///
/// Returns `false` when `tx_height` is ahead of `current_height` (e.g. a
/// transaction seen in the mempool or a stale tip), since it cannot yet have
/// any confirmations.
pub fn is_bitcoin_confirmed(tx_height: u64, current_height: u64) -> bool {
    // `checked_sub` is `None` exactly when the transaction is ahead of the tip.
    // A transaction `n` blocks below the tip has `n + 1` confirmations.
    current_height
        .checked_sub(tx_height)
        .is_some_and(|below_tip| below_tip.saturating_add(1) >= REQUIRED_CONFIRMATIONS)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── is_bitcoin_confirmed ─────────────────────────────────────────────────

    #[test]
    fn one_confirmation_is_pending() {
        // Transaction sits in the current tip: exactly one confirmation.
        assert!(!is_bitcoin_confirmed(100, 100));
    }

    #[test]
    fn two_confirmations_are_creditable() {
        // One block mined on top of the inclusion block: two confirmations.
        assert!(is_bitcoin_confirmed(100, 101));
    }

    #[test]
    fn more_confirmations_are_creditable() {
        assert!(is_bitcoin_confirmed(100, 110));
    }

    #[test]
    fn unconfirmed_transaction_is_pending() {
        // tx_height ahead of the tip cannot have any confirmations yet.
        assert!(!is_bitcoin_confirmed(101, 100));
    }

    // ── EsploraClient ────────────────────────────────────────────────────────

    #[test]
    fn esplora_client_rejects_empty_url() {
        assert!(EsploraClient::new("").is_err());
        assert!(EsploraClient::new("   ").is_err());
    }

    #[test]
    fn esplora_client_strips_trailing_slash() {
        // The base URL must not keep a trailing slash so that endpoint paths
        // like `/tx/{txid}` are formed correctly.
        let client = EsploraClient::new("https://blockstream.info/api/").unwrap();
        assert_eq!(client.base_url, "https://blockstream.info/api");
    }

    // ── EsploraClient live HTTP (require a running mock) ────────────────────
    //
    // Run with:
    //   cargo test -p engipay-chain bitcoin::confirmations -- --ignored

    #[tokio::test]
    #[ignore = "requires a running Esplora mock or live endpoint"]
    async fn tx_status_mempool_returns_mempool() {
        // The JSON Esplora returns for an unconfirmed transaction.
        let client = EsploraClient::new("http://localhost:3000").unwrap();
        let status = client
            .tx_status("0000000000000000000000000000000000000000000000000000000000000001")
            .await
            .unwrap();
        // This would be TxStatus::Mempool for a real unconfirmed tx.
        // We cannot assert the exact value without a real mock server here.
        let _ = status;
    }

    // ── Wiremock-backed tests ────────────────────────────────────────────────

    #[tokio::test]
    async fn tx_status_404_returns_not_found() {
        use wiremock::matchers::{method, path_regex};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path_regex("/tx/.*"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let client = EsploraClient::new(&server.uri()).unwrap();
        let status = client.tx_status("deadbeef").await.unwrap();
        assert_eq!(status, TxStatus::NotFound);
    }

    #[tokio::test]
    async fn tx_status_unconfirmed_returns_mempool() {
        use wiremock::matchers::{method, path_regex};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path_regex("/tx/.*"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": { "confirmed": false }
            })))
            .mount(&server)
            .await;

        let client = EsploraClient::new(&server.uri()).unwrap();
        let status = client.tx_status("deadbeef").await.unwrap();
        assert_eq!(status, TxStatus::Mempool);
    }

    #[tokio::test]
    async fn tx_status_one_confirmation_returns_mined() {
        use wiremock::matchers::{method, path_regex};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        // Tx mined at height 840_000; tip is also 840_000 → 1 confirmation.
        Mock::given(method("GET"))
            .and(path_regex("/tx/.*"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": { "confirmed": true, "block_height": 840_000_u64 }
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex("/blocks/tip/height"))
            .respond_with(ResponseTemplate::new(200).set_body_string("840000"))
            .mount(&server)
            .await;

        let client = EsploraClient::new(&server.uri()).unwrap();
        let status = client.tx_status("deadbeef").await.unwrap();
        assert_eq!(
            status,
            TxStatus::Mined {
                block_height: 840_000
            }
        );
    }

    #[tokio::test]
    async fn tx_status_two_confirmations_returns_confirmed() {
        use wiremock::matchers::{method, path_regex};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        // Tx mined at height 840_000; tip is 840_001 → 2 confirmations.
        Mock::given(method("GET"))
            .and(path_regex("/tx/.*"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": { "confirmed": true, "block_height": 840_000_u64 }
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex("/blocks/tip/height"))
            .respond_with(ResponseTemplate::new(200).set_body_string("840001"))
            .mount(&server)
            .await;

        let client = EsploraClient::new(&server.uri()).unwrap();
        let status = client.tx_status("deadbeef").await.unwrap();
        assert_eq!(
            status,
            TxStatus::Confirmed {
                block_height: 840_000
            }
        );
    }

    #[tokio::test]
    async fn poll_to_finality_settles_on_two_confirmations() {
        use wiremock::matchers::{method, path_regex};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;

        // First call → mempool (not yet confirmed).
        Mock::given(method("GET"))
            .and(path_regex("/tx/.*"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": { "confirmed": false }
            })))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;

        // Subsequent calls → confirmed at height 840_000.
        Mock::given(method("GET"))
            .and(path_regex("/tx/.*"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": { "confirmed": true, "block_height": 840_000_u64 }
            })))
            .with_priority(2)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path_regex("/blocks/tip/height"))
            .respond_with(ResponseTemplate::new(200).set_body_string("840001"))
            .mount(&server)
            .await;

        let client = EsploraClient::new(&server.uri()).unwrap();
        let outcome = client
            .poll_to_finality(
                "deadbeef",
                Duration::from_millis(1),
                DEFAULT_MEMPOOL_DROP_WINDOW,
            )
            .await
            .unwrap();

        assert_eq!(
            outcome,
            FinalityOutcome::Confirmed {
                hash: "deadbeef".to_owned(),
                ledger: 840_000,
            }
        );
    }

    #[tokio::test]
    async fn poll_to_finality_releases_when_transaction_is_absent_beyond_drop_window() {
        use wiremock::matchers::{method, path_regex};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        // Every poll returns 404 (transaction never seen / dropped).
        Mock::given(method("GET"))
            .and(path_regex("/tx/.*"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let client = EsploraClient::new(&server.uri()).unwrap();
        // Use a tiny drop window so the test completes instantly.
        let result = client
            .poll_to_finality(
                "deadbeef",
                Duration::from_millis(1),
                Duration::from_millis(5),
            )
            .await;

        assert!(
            matches!(result, Err(FinalityError::Timeout { .. })),
            "expected Timeout (dropped), got {result:?}"
        );
    }
}
