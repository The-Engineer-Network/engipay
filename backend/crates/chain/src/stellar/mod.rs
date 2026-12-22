//! Stellar: deposits into muxed custody addresses, and payments out.
//!
//! Talks to Horizon over HTTPS. Horizon only reads the chain and relays signed
//! transactions; it never sees a key.

pub mod broadcast;
pub mod cursor;
pub mod horizon;
pub mod network;
pub mod payment;
pub mod sep10;
pub mod sep24;
pub mod settlement;
pub mod soroban;
pub mod watcher;

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use engipay_core::Chain;
use engipay_core::stellar::{StellarAddress, parse_address};
use tracing::{error, warn};

use self::horizon::{Account, Page, PaymentRecord, Root, Submitted, TransactionCache};
pub use self::network::StellarNetwork;
use self::payment::{PaymentRequest, RefundRequest, StellarSigner};
use crate::{ChainClient, ChainError, EventStream, ObservedDeposit, UnsupportedIncomingPayment};

/// Records per Horizon page, the maximum it allows.
const PAGE_LIMIT: usize = 200;
/// Pages read per call, so one poll cannot run unbounded after downtime. The
/// caller resumes from the last ledger it saw.
const MAX_PAGES: usize = 25;
/// How long a signed payment stays valid if it does not land.
const PAYMENT_VALIDITY: Duration = Duration::from_secs(120);

/// A signed payment that has not been submitted yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedPayment {
    /// The transaction hash, lowercase hex, as Horizon reports it.
    pub hash: String,
    /// The signed envelope, base64 XDR.
    pub envelope_xdr: String,
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Debug, Clone)]
pub struct StellarConfig {
    pub network: StellarNetwork,
    pub horizon_url: String,
    /// The Stellar RPC (ex-Soroban RPC) endpoint for `getEvents`. Used to
    /// detect Soroban contract token transfers that Horizon does not report.
    pub rpc_url: String,
    /// The custody account deposits arrive in, `G...`.
    pub custody_account: String,
    /// Feature flag controlling whether Circle's EURC is enabled.
    pub eurc_enabled: bool,
}

impl StellarConfig {
    pub fn new(
        network: StellarNetwork,
        horizon_url: Option<String>,
        custody_account: &str,
    ) -> Result<Self, ChainError> {
        Self::new_with_rpc(network, horizon_url, None, custody_account)
    }

    /// Creates a config with an explicit Stellar RPC URL. Pass `None` to use
    /// the network's default.
    pub fn new_with_rpc(
        network: StellarNetwork,
        horizon_url: Option<String>,
        rpc_url: Option<String>,
        custody_account: &str,
    ) -> Result<Self, ChainError> {
        match parse_address(custody_account) {
            Ok(StellarAddress::Account(account)) => Ok(Self {
                network,
                horizon_url: horizon_url
                    .filter(|url| !url.trim().is_empty())
                    .unwrap_or_else(|| network.default_horizon_url().to_owned())
                    .trim_end_matches('/')
                    .to_owned(),
                rpc_url: rpc_url
                    .filter(|url| !url.trim().is_empty())
                    .unwrap_or_else(|| network.default_rpc_url().to_owned())
                    .trim_end_matches('/')
                    .to_owned(),
                custody_account: account,
                eurc_enabled: false,
            }),
            _ => Err(ChainError::Config(
                "the Stellar custody account must be a plain G... address".to_owned(),
            )),
        }
    }

    /// Enables or disables EURC support on this Stellar client.
    pub fn with_eurc_enabled(mut self, enabled: bool) -> Self {
        self.eurc_enabled = enabled;
        self
    }
}

#[derive(Debug)]
pub struct StellarClient {
    config: StellarConfig,
    http: reqwest::Client,
    /// Short-lived cache for `GET /transactions/{hash}` responses.
    /// Wrapped in a `Mutex` so `deposits_since` (which takes `&self` via the
    /// trait) can populate the cache without needing `&mut self`.
    transaction_cache: Mutex<TransactionCache>,
}

impl Clone for StellarClient {
    fn clone(&self) -> Self {
        Self {
            config: self.config.clone(),
            http: self.http.clone(),
            // Clone the inner cache; each instance gets an independent copy.
            // The cache is short-lived (60-second TTL) so a stale snapshot is
            // harmless.
            transaction_cache: Mutex::new(
                self.transaction_cache
                    .lock()
                    .expect("transaction cache lock poisoned")
                    .clone(),
            ),
        }
    }
}

impl StellarClient {
    pub fn new(config: StellarConfig) -> Result<Self, ChainError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .user_agent(concat!("engipay-chain/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|error| ChainError::Unavailable(error.to_string()))?;
        Ok(Self {
            config,
            http,
            transaction_cache: Mutex::new(TransactionCache::new()),
        })
    }

    pub fn config(&self) -> &StellarConfig {
        &self.config
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T, ChainError> {
        self.get_with_retry(path, 0).await
    }

    async fn get_with_retry<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        attempt: u32,
    ) -> Result<T, ChainError> {
        const MAX_RETRIES: u32 = 5;
        const INITIAL_DELAY_MS: u64 = 500;
        const MAX_DELAY_MS: u64 = 30_000;

        let url = format!("{}{path}", self.config.horizon_url);
        let response = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|error| ChainError::Unavailable(error.to_string()))?;
        let status = response.status();

        if status.is_success() {
            return response.json().await.map_err(|error| {
                ChainError::Unavailable(format!("unexpected Horizon response: {error}"))
            });
        }

        let is_retryable = matches!(status.as_u16(), 429 | 502 | 503 | 504);
        if !is_retryable || attempt >= MAX_RETRIES {
            return Err(ChainError::Unavailable(format!(
                "Horizon returned {status} for {path}"
            )));
        }

        let jittered_delay = backoff_delay_ms(attempt, INITIAL_DELAY_MS, MAX_DELAY_MS);

        warn!(
            status = status.as_u16(),
            attempt = attempt.saturating_add(1),
            max_retries = MAX_RETRIES,
            delay_ms = jittered_delay,
            "Horizon returned transient error, retrying"
        );

        tokio::time::sleep(Duration::from_millis(jittered_delay)).await;
        // Boxed: an async fn that calls itself needs indirection to have a
        // finite size.
        Box::pin(self.get_with_retry(path, attempt.saturating_add(1))).await
    }

    /// The account's current sequence number.
    pub async fn sequence(&self, account: &str) -> Result<i64, ChainError> {
        let account: Account = self.get(&format!("/accounts/{account}")).await?;
        account
            .sequence
            .parse()
            .map_err(|_| ChainError::Unavailable("Horizon returned a bad sequence".to_owned()))
    }

    /// The Stellar assets held by the custody account as `(Asset, stroops)` pairs.
    ///
    /// Only XLM and USDC (from Circle's canonical issuer on this network) are
    /// returned; balances for unknown or untrusted tokens are silently ignored
    /// because the ledger does not track them.
    ///
    /// Amounts are in stroops (10^-7 of the base unit), matching the ledger's
    /// internal representation for `Asset::Xlm` and `Asset::Usdc` on Stellar.
    pub async fn custody_balances(&self) -> Result<Vec<(engipay_core::Asset, i128)>, ChainError> {
        use engipay_core::Asset;
        let account: Account = self
            .get(&format!("/accounts/{}", self.config.custody_account))
            .await?;
        let mut out = Vec::new();
        for bal in &account.balances {
            let stroops = horizon::parse_stroops(&bal.balance).ok_or_else(|| {
                ChainError::Unavailable(format!(
                    "Horizon returned unparseable balance {:?}",
                    bal.balance
                ))
            })?;
            match bal.asset_type.as_str() {
                "native" => out.push((Asset::Xlm, i128::from(stroops))),
                "credit_alphanum4"
                    if bal.asset_code.as_deref() == Some("USDC")
                        && bal.asset_issuer.as_deref()
                            == Some(self.config.network.usdc_issuer()) =>
                {
                    out.push((Asset::Usdc, i128::from(stroops)));
                }
                "credit_alphanum4"
                    if self.config.eurc_enabled
                        && bal.asset_code.as_deref() == Some("EURC")
                        && bal.asset_issuer.as_deref()
                            == Some(self.config.network.eurc_issuer()) =>
                {
                    out.push((Asset::Eurc, i128::from(stroops)));
                }
                _ => {}
            }
        }
        Ok(out)
    }

    /// The p90 fee charged per operation in Horizon's last ledger, in stroops,
    /// clamped to [`payment::BASE_FEE`]..=[`payment::MAX_FEE`]. Falls back to
    /// [`payment::BASE_FEE`] if the endpoint is unavailable or returns
    /// unparseable data, so a momentary Horizon outage never blocks a payment.
    pub async fn recommended_fee(&self) -> u32 {
        use self::horizon::FeeStats;
        match self.get::<FeeStats>("/fee_stats").await {
            Ok(stats) => stats
                .fee_charged
                .p90
                .parse::<u32>()
                .unwrap_or(payment::BASE_FEE)
                .clamp(payment::BASE_FEE, payment::MAX_FEE),
            Err(_) => payment::BASE_FEE,
        }
    }

    /// Fetches the details for a single transaction, using the in-process
    /// cache to avoid redundant round-trips.
    ///
    /// Multi-operation transactions produce one `PaymentRecord` per operation,
    /// all sharing the same `transaction_hash`. Without caching each operation
    /// would trigger a separate `GET /transactions/{hash}`. With the 60-second
    /// TTL cache only the first call goes to Horizon; subsequent lookups within
    /// the same polling window are served from memory.
    pub async fn fetch_transaction(
        &self,
        tx_hash: &str,
    ) -> Result<horizon::JoinedTransaction, ChainError> {
        // Fast path: check the cache under the lock, then release it before
        // any await so we never hold a lock across an async boundary.
        {
            let cache = self
                .transaction_cache
                .lock()
                .expect("transaction cache lock poisoned");
            if let Some(cached) = cache.get(tx_hash) {
                return Ok(cached.clone());
            }
        }

        // Cache miss: fetch from Horizon.
        let fetched: horizon::JoinedTransaction =
            self.get(&format!("/transactions/{tx_hash}")).await?;

        // Populate the cache before returning.
        {
            let mut cache = self
                .transaction_cache
                .lock()
                .expect("transaction cache lock poisoned");
            cache.insert(tx_hash.to_owned(), fetched.clone());
        }

        Ok(fetched)
    }

    /// Builds, signs and submits a payment from the signer's account. Returns
    /// the transaction hash once the network has accepted it into a ledger.
    pub async fn send_payment(
        &self,
        signer: &dyn StellarSigner,
        request: &PaymentRequest,
    ) -> Result<String, ChainError> {
        let prepared = self.prepare_payment(signer, request).await?;
        self.submit_prepared(&prepared).await
    }

    /// Whether `account` currently holds a trustline for the raw asset.
    ///
    /// A refund payment of an issued asset only lands when the destination
    /// holds a trustline for that exact code and issuer, so this is checked
    /// before a refund is attempted.
    pub async fn has_trustline(
        &self,
        account: &str,
        asset_code: &str,
        asset_issuer: &str,
    ) -> Result<bool, ChainError> {
        let account: Account = self.get(&format!("/accounts/{account}")).await?;
        Ok(account.balances.iter().any(|balance| {
            balance.asset_code.as_deref() == Some(asset_code)
                && balance.asset_issuer.as_deref() == Some(asset_issuer)
        }))
    }

    /// Unsupported incoming payments from ledger `height` onwards.
    ///
    /// These are successful payments into the custody account of assets
    /// EngiPay does not credit (a USDC from any issuer other than Circle's,
    /// EURC while the feature flag is off, or any other token). They are
    /// never returned by [`deposits_since`](Self::deposits_since), so they
    /// can never reach a user balance; callers record and refund them instead.
    pub async fn unsupported_payments_since(
        &self,
        height: u64,
    ) -> Result<Vec<UnsupportedIncomingPayment>, ChainError> {
        let latest = self.latest_height().await?;
        let mut cursor = horizon::cursor_for_ledger(height)
            .ok_or_else(|| ChainError::Unavailable("ledger height out of range".to_owned()))?
            .to_string();
        let mut unsupported = Vec::new();

        for _ in 0..MAX_PAGES {
            let page: Page<PaymentRecord> = self
                .get(&format!(
                    "/accounts/{}/payments?join=transactions&order=asc&limit={PAGE_LIMIT}&cursor={cursor}",
                    self.config.custody_account
                ))
                .await?;
            let records = page.embedded.records;
            let full_page = records.len() == PAGE_LIMIT;

            for record in &records {
                let mut record_with_tx = record.clone();
                if record_with_tx.transaction.is_none() {
                    match self.fetch_transaction(&record.transaction_hash).await {
                        Ok(tx) => record_with_tx.transaction = Some(tx),
                        Err(error) => {
                            warn!(
                                transaction = %record.transaction_hash,
                                operation = %record.paging_token,
                                ?error,
                                "could not fetch transaction details"
                            );
                        }
                    }
                }

                if let Err(horizon::Skipped::UnsupportedAsset {
                    code,
                    issuer,
                    counterfeit_usdc,
                    sender,
                    amount_stroops,
                    reference,
                }) = horizon::deposit_from_record_with_eurc(
                    &record_with_tx,
                    &self.config.custody_account,
                    self.config.network,
                    latest,
                    self.config.eurc_enabled,
                ) {
                    unsupported.push(UnsupportedIncomingPayment {
                        reference,
                        sender: sender.unwrap_or_default(),
                        asset_code: code,
                        asset_issuer: issuer,
                        amount_stroops: amount_stroops.unwrap_or(0),
                        counterfeit_usdc,
                    });
                }
            }

            if let Ok(mut cache) = self.transaction_cache.lock() {
                cache.evict_expired();
            }

            match records.last() {
                Some(last) if full_page => cursor.clone_from(&last.paging_token),
                _ => break,
            }
        }

        Ok(unsupported)
    }

    /// Builds, signs and submits a refund of an unsupported incoming asset.
    ///
    /// The transaction pays the received asset itself back to the sender from
    /// the signer's account, so it is signed by the custody key. Errors carry
    /// the same meaning as [`send_payment`](Self::send_payment).
    pub async fn send_refund(
        &self,
        signer: &dyn StellarSigner,
        request: &RefundRequest,
    ) -> Result<String, ChainError> {
        let source = signer.account();
        let (sequence, fee) = tokio::join!(self.sequence(&source), self.recommended_fee());
        let sequence = sequence?;
        let valid_until = SystemTime::now()
            .checked_add(PAYMENT_VALIDITY)
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|elapsed| elapsed.as_secs())
            .ok_or_else(|| ChainError::Config("system clock is before 1970".to_owned()))?;

        let transaction =
            payment::build_refund_payment(&signer.public_key(), sequence, request, valid_until, fee)
                .map_err(|error| ChainError::Rejected(error.to_string()))?;
        let (envelope, hash) = payment::sign(transaction, signer, self.config.network)
            .map_err(|error| ChainError::Rejected(error.to_string()))?;
        let envelope_xdr = payment::envelope_base64(&envelope)
            .map_err(|error| ChainError::Rejected(error.to_string()))?;

        let prepared = PreparedPayment {
            hash: hex_lower(&hash),
            envelope_xdr,
        };
        self.submit_prepared(&prepared).await
    }

    /// Builds and signs a payment without submitting it. Nothing has reached
    /// the network when this returns, so any error here is safe to retry.
    ///
    /// Errors: [`ChainError::Unavailable`] if Horizon could not be read,
    /// [`ChainError::Rejected`] if the request itself is invalid (bad
    /// destination, oversized memo, ...).
    pub async fn prepare_payment(
        &self,
        signer: &dyn StellarSigner,
        request: &PaymentRequest,
    ) -> Result<PreparedPayment, ChainError> {
        let source = signer.account();
        let (sequence, fee) = tokio::join!(self.sequence(&source), self.recommended_fee());
        let sequence = sequence?;
        let valid_until = SystemTime::now()
            .checked_add(PAYMENT_VALIDITY)
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|elapsed| elapsed.as_secs())
            .ok_or_else(|| ChainError::Config("system clock is before 1970".to_owned()))?;

        let transaction = payment::build_payment(
            &signer.public_key(),
            sequence,
            request,
            self.config.network,
            valid_until,
            fee,
        )
        .map_err(|error| ChainError::Rejected(error.to_string()))?;
        let (envelope, hash) = payment::sign(transaction, signer, self.config.network)
            .map_err(|error| ChainError::Rejected(error.to_string()))?;
        let envelope_xdr = payment::envelope_base64(&envelope)
            .map_err(|error| ChainError::Rejected(error.to_string()))?;

        Ok(PreparedPayment {
            hash: hex_lower(&hash),
            envelope_xdr,
        })
    }

    /// Submits a payment from [`prepare_payment`](Self::prepare_payment).
    ///
    /// An [`ChainError::Unavailable`] from here is ambiguous: Horizon may have
    /// relayed the transaction before the connection failed. Callers must not
    /// sign a fresh transaction for the same payment until they have checked
    /// [`PreparedPayment::hash`] or the time bounds have passed.
    pub async fn submit_prepared(&self, prepared: &PreparedPayment) -> Result<String, ChainError> {
        self.submit_with_retry(&prepared.envelope_xdr, 0)
            .await
            .map(|submitted| submitted.hash)
    }

    /// Submits a signed transaction envelope (base64 XDR) to Horizon's
    /// `POST /transactions` and returns the hash and ledger Horizon reports.
    ///
    /// Errors say whether the transaction can still land:
    ///
    /// * [`ChainError::Rejected`] ΓÇö Horizon answered `400`: the network
    ///   refused it, with the result codes in the message. It did not land.
    /// * [`ChainError::Unavailable`] ΓÇö no definitive answer (unreachable,
    ///   timeouts, `5xx` after retries). It may still land, so callers must not
    ///   release funds on this error.
    pub async fn submit_transaction(&self, envelope_xdr: &str) -> Result<Submitted, ChainError> {
        self.submit_with_retry(envelope_xdr, 0).await
    }

    /// Looks a transaction up by hash, bypassing the cache. `Ok(None)` when
    /// Horizon has never seen it.
    pub async fn find_transaction(
        &self,
        tx_hash: &str,
    ) -> Result<Option<horizon::JoinedTransaction>, ChainError> {
        let response = self
            .http
            .get(format!(
                "{}/transactions/{tx_hash}",
                self.config.horizon_url
            ))
            .send()
            .await
            .map_err(|error| ChainError::Unavailable(error.to_string()))?;
        match response.status() {
            status if status.is_success() => response.json().await.map(Some).map_err(|error| {
                ChainError::Unavailable(format!("unexpected Horizon response: {error}"))
            }),
            reqwest::StatusCode::NOT_FOUND => Ok(None),
            status => Err(ChainError::Unavailable(format!(
                "Horizon returned {status} for transaction {tx_hash}"
            ))),
        }
    }

    async fn submit_with_retry(
        &self,
        encoded: &str,
        attempt: u32,
    ) -> Result<Submitted, ChainError> {
        const MAX_RETRIES: u32 = 5;
        const INITIAL_DELAY_MS: u64 = 500;
        const MAX_DELAY_MS: u64 = 30_000;

        let response = self
            .http
            .post(format!("{}/transactions", self.config.horizon_url))
            .form(&[("tx", encoded)])
            .send()
            .await
            .map_err(|error| ChainError::Unavailable(error.to_string()))?;

        let status = response.status();
        if status.is_success() {
            // Accepted, but an unreadable body leaves the hash unknown: report
            // it as unknown rather than rejected, because it did land.
            let body = response
                .bytes()
                .await
                .map_err(|error| ChainError::Unavailable(error.to_string()))?;
            let submitted = horizon::parse_submitted(&body)?;
            tracing::info!(hash = %submitted.hash, ledger = submitted.ledger, "stellar payment landed");
            return Ok(submitted);
        }

        if status == reqwest::StatusCode::BAD_REQUEST {
            let body = response.bytes().await.unwrap_or_default();
            return Err(ChainError::Rejected(horizon::submit_problem_detail(
                status.as_u16(),
                &body,
            )));
        }

        let is_retryable = matches!(status.as_u16(), 429 | 502 | 503 | 504);
        if !is_retryable || attempt >= MAX_RETRIES {
            return Err(ChainError::Unavailable(format!(
                "Horizon returned {status} on submission; the outcome is unknown"
            )));
        }

        let jittered_delay = backoff_delay_ms(attempt, INITIAL_DELAY_MS, MAX_DELAY_MS);

        warn!(
            status = status.as_u16(),
            attempt = attempt.saturating_add(1),
            max_retries = MAX_RETRIES,
            delay_ms = jittered_delay,
            "Horizon returned transient error on payment submission, retrying"
        );

        tokio::time::sleep(Duration::from_millis(jittered_delay)).await;
        Box::pin(self.submit_with_retry(encoded, attempt.saturating_add(1))).await
    }
}

impl ChainClient for StellarClient {
    fn chain(&self) -> Chain {
        Chain::Stellar
    }

    async fn latest_height(&self) -> Result<u64, ChainError> {
        let root: Root = self.get("/").await?;
        Ok(root.history_latest_ledger)
    }

    /// Deposits into the custody account from ledger `height` onwards.
    async fn deposits_since(&self, height: u64) -> Result<Vec<ObservedDeposit>, ChainError> {
        let latest = self.latest_height().await?;
        let mut cursor = horizon::cursor_for_ledger(height)
            .ok_or_else(|| ChainError::Unavailable("ledger height out of range".to_owned()))?
            .to_string();
        let mut deposits = Vec::new();

        for _ in 0..MAX_PAGES {
            let page: Page<PaymentRecord> = self
                .get(&format!(
                    "/accounts/{}/payments?join=transactions&order=asc&limit={PAGE_LIMIT}&cursor={cursor}",
                    self.config.custody_account
                ))
                .await?;
            let records = page.embedded.records;
            let full_page = records.len() == PAGE_LIMIT;

            for record in &records {
                // Prefer the inlined transaction from `join=transactions`. If it
                // is absent (e.g. the endpoint returned a stripped record), fall
                // back to an explicit `GET /transactions/{hash}` which benefits
                // from the 60-second cache ΓÇö critical for multi-operation
                // transactions where every operation shares the same hash.
                let mut record_with_tx = record.clone();
                if record_with_tx.transaction.is_none() {
                    match self.fetch_transaction(&record.transaction_hash).await {
                        Ok(tx) => record_with_tx.transaction = Some(tx),
                        Err(error) => {
                            warn!(
                                transaction = %record.transaction_hash,
                                operation = %record.paging_token,
                                ?error,
                                "could not fetch transaction details"
                            );
                        }
                    }
                }

                match horizon::deposit_from_record_with_eurc(
                    &record_with_tx,
                    &self.config.custody_account,
                    self.config.network,
                    latest,
                    self.config.eurc_enabled,
                ) {
                    Ok(deposit) => deposits.push(deposit),
                    Err(horizon::Skipped::NotIncoming) => {}
                    Err(reason) => {
                        let is_security_sensitive = reason.is_security_sensitive();
                        if is_security_sensitive {
                            error!(
                                transaction = %record.transaction_hash,
                                operation = %record.paging_token,
                                from = ?record.from,
                                to = ?record.to,
                                to_muxed = ?record.to_muxed,
                                asset_code = ?record.asset_code,
                                asset_issuer = ?record.asset_issuer,
                                amount = ?record.amount,
                                ?reason,
                                "SECURITY: unauthorized asset transferred to custody; quarantined for review"
                            );
                        } else {
                            warn!(
                                transaction = %record.transaction_hash,
                                operation = %record.paging_token,
                                ?reason,
                                "stellar payment into custody was not credited"
                            );
                        }
                    }
                }
            }

            // Evict stale cache entries once per page so memory stays bounded
            // across long polling loops.
            if let Ok(mut cache) = self.transaction_cache.lock() {
                cache.evict_expired();
            }

            match records.last() {
                Some(last) if full_page => cursor.clone_from(&last.paging_token),
                _ => break,
            }
        }

        // Merge Soroban SAC transfer events alongside Horizon payments.
        // A Soroban wallet transfer never appears in Horizon's payments stream,
        // so we poll the Stellar RPC `getEvents` endpoint in parallel.
        // If the RPC is unreachable we log a warning but still return the
        // Horizon deposits — partial data is better than a hard failure.
        match soroban::soroban_deposits_since_with_eurc(
            &self.http,
            &self.config.rpc_url,
            self.config.network,
            &self.config.custody_account,
            height,
            latest,
            self.config.eurc_enabled,
        )
        .await
        {
            Ok(soroban_deposits) => deposits.extend(soroban_deposits),
            Err(error) => {
                warn!(
                    %error,
                    rpc_url = %self.config.rpc_url,
                    "Stellar RPC unavailable; Soroban transfer events not checked this poll"
                );
            }
        }

        Ok(deposits)
    }

    async fn stream_events(
        self: Arc<Self>,
        from_height: u64,
        poll_interval: Duration,
    ) -> Result<EventStream, ChainError> {
        // Stellar finality is deterministic and Horizon does not offer a push
        // stream, so we use the polling fallback provided by the crate.
        Ok(crate::polling_stream(self, from_height, poll_interval))
    }
}

/// Exponential backoff with a little jitter, in milliseconds.
///
/// Integer arithmetic only: the workspace denies operations that can overflow
/// or truncate silently, and a retry delay is not worth a panic.
fn backoff_delay_ms(attempt: u32, initial_ms: u64, max_ms: u64) -> u64 {
    let delay = initial_ms
        .checked_mul(1u64.checked_shl(attempt.min(16)).unwrap_or(u64::MAX))
        .unwrap_or(max_ms)
        .min(max_ms);
    // Spread retries out by up to a tenth of the delay, so several callers
    // waiting on the same outage do not return at the same instant.
    let spread = delay.checked_div(10).unwrap_or(0);
    let offset = u64::from(attempt)
        .wrapping_mul(2_654_435_761)
        .checked_rem(spread.saturating_add(1))
        .unwrap_or(0);
    // Clamped again: the jitter must never push a delay past the ceiling.
    delay
        .saturating_sub(spread.checked_div(2).unwrap_or(0))
        .saturating_add(offset)
        .min(max_ms)
}

#[cfg(test)]
mod backoff_tests {
    use super::backoff_delay_ms;

    #[test]
    fn grows_with_each_attempt_and_stops_at_the_ceiling() {
        let first = backoff_delay_ms(0, 500, 30_000);
        let second = backoff_delay_ms(1, 500, 30_000);
        assert!(first < second, "{first} < {second}");
        for attempt in 0..40 {
            assert!(backoff_delay_ms(attempt, 500, 30_000) <= 30_000);
        }
    }

    #[test]
    fn never_overflows_on_absurd_attempts() {
        assert!(backoff_delay_ms(u32::MAX, u64::MAX, 30_000) <= 30_000);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use engipay_core::{Asset, Money};

    fn account(seed: u8) -> String {
        stellar_strkey::ed25519::PublicKey([seed; 32])
            .to_string()
            .as_str()
            .to_owned()
    }

    async fn client(server: &MockServer) -> StellarClient {
        let config =
            StellarConfig::new(StellarNetwork::Testnet, Some(server.uri()), &account(1)).unwrap();
        StellarClient::new(config).unwrap()
    }

    #[test]
    fn custody_must_be_a_plain_account() {
        let muxed = engipay_core::stellar::muxed_deposit_address(&account(1), 5).unwrap();
        assert!(StellarConfig::new(StellarNetwork::Testnet, None, &muxed).is_err());
        assert!(StellarConfig::new(StellarNetwork::Testnet, None, "nope").is_err());
        let config = StellarConfig::new(StellarNetwork::Testnet, None, &account(1)).unwrap();
        assert_eq!(config.horizon_url, "https://horizon-testnet.stellar.org");
    }

    #[tokio::test]
    async fn reads_deposits_from_the_ledger_cursor() {
        let server = MockServer::start().await;
        let custody = account(1);
        let muxed = engipay_core::stellar::muxed_deposit_address(&custody, 9).unwrap();

        Mock::given(method("GET"))
            .and(path("/"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "history_latest_ledger": 50 })),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/accounts/{custody}/payments")))
            .and(query_param("cursor", (48i64 << 32).to_string()))
            .and(query_param("join", "transactions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "_embedded": { "records": [
                    {
                        "paging_token": "206158434305",
                        "type": "payment",
                        "transaction_hash": "feed",
                        "transaction_successful": true,
                        "to": custody,
                        "to_muxed": muxed,
                        "asset_type": "native",
                        "amount": "4.0000000",
                        "transaction": { "ledger": 48, "successful": true }
                    },
                    {
                        "paging_token": "206158434306",
                        "type": "payment",
                        "transaction_hash": "beef",
                        "transaction_successful": true,
                        "to": custody,
                        "asset_type": "credit_alphanum4",
                        "asset_code": "USDC",
                        "asset_issuer": account(3),
                        "amount": "4.0000000",
                        "transaction": { "ledger": 48, "successful": true }
                    }
                ]}
            })))
            .mount(&server)
            .await;

        let deposits = client(&server).await.deposits_since(48).await.unwrap();
        assert_eq!(deposits.len(), 1, "fake USDC must not be credited");
        assert_eq!(deposits[0].money, Money::from_minor(Asset::Xlm, 40_000_000));
        assert_eq!(deposits[0].address, muxed);
        assert_eq!(deposits[0].confirmations, 3);
    }

    /// Counterfeit USDC (USDC from any issuer other than Circle) must never be
    /// credited, regardless of how many counterfeit tokens are sent in a batch.
    /// Each refused record triggers the dedicated "counterfeit USDC" warn log.
    #[tokio::test]
    async fn counterfeit_usdc_is_never_credited() {
        let server = MockServer::start().await;
        let custody = account(1);

        Mock::given(method("GET"))
            .and(path("/"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "history_latest_ledger": 50 })),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/accounts/{custody}/payments")))
            .and(query_param("join", "transactions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "_embedded": { "records": [
                    // Counterfeit USDC alphanum4 from a random issuer.
                    {
                        "paging_token": "1",
                        "type": "payment",
                        "transaction_hash": "aaa",
                        "transaction_successful": true,
                        "to": custody,
                        "asset_type": "credit_alphanum4",
                        "asset_code": "USDC",
                        "asset_issuer": account(5),
                        "amount": "100.0000000",
                        "transaction": { "ledger": 48, "successful": true }
                    },
                    // Counterfeit USDC alphanum12 (padded code) ΓÇö still counterfeit.
                    {
                        "paging_token": "2",
                        "type": "payment",
                        "transaction_hash": "bbb",
                        "transaction_successful": true,
                        "to": custody,
                        "asset_type": "credit_alphanum12",
                        "asset_code": "USDC",
                        "asset_issuer": account(6),
                        "amount": "50.0000000",
                        "transaction": { "ledger": 48, "successful": true }
                    },
                    // Mainnet Circle USDC is not valid on testnet.
                    {
                        "paging_token": "3",
                        "type": "payment",
                        "transaction_hash": "ccc",
                        "transaction_successful": true,
                        "to": custody,
                        "asset_type": "credit_alphanum4",
                        "asset_code": "USDC",
                        "asset_issuer": StellarNetwork::Mainnet.usdc_issuer(),
                        "amount": "25.0000000",
                        "transaction": { "ledger": 48, "successful": true }
                    }
                ]}
            })))
            .mount(&server)
            .await;

        let deposits = client(&server).await.deposits_since(48).await.unwrap();
        assert_eq!(
            deposits.len(),
            0,
            "no counterfeit USDC variant must ever be credited"
        );
    }

    /// Real Circle USDC on testnet is accepted; a USDC token from the mainnet
    /// Circle issuer is rejected even though the address is a known Circle key.
    #[tokio::test]
    async fn only_circle_testnet_usdc_is_credited() {
        let server = MockServer::start().await;
        let custody = account(1);
        let muxed = engipay_core::stellar::muxed_deposit_address(&custody, 7).unwrap();

        Mock::given(method("GET"))
            .and(path("/"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "history_latest_ledger": 60 })),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/accounts/{custody}/payments")))
            .and(query_param("join", "transactions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "_embedded": { "records": [
                    // Legitimate Circle USDC on testnet ΓÇö must be credited.
                    {
                        "paging_token": "10",
                        "type": "payment",
                        "transaction_hash": "good",
                        "transaction_successful": true,
                        "to": custody,
                        "to_muxed": muxed,
                        "asset_type": "credit_alphanum4",
                        "asset_code": "USDC",
                        "asset_issuer": StellarNetwork::Testnet.usdc_issuer(),
                        "amount": "5.0000000",
                        "transaction": { "ledger": 58, "successful": true }
                    },
                    // Mainnet Circle issuer on testnet ΓÇö different network, must be refused.
                    {
                        "paging_token": "11",
                        "type": "payment",
                        "transaction_hash": "bad",
                        "transaction_successful": true,
                        "to": custody,
                        "asset_type": "credit_alphanum4",
                        "asset_code": "USDC",
                        "asset_issuer": StellarNetwork::Mainnet.usdc_issuer(),
                        "amount": "5.0000000",
                        "transaction": { "ledger": 58, "successful": true }
                    }
                ]}
            })))
            .mount(&server)
            .await;

        let deposits = client(&server).await.deposits_since(58).await.unwrap();
        assert_eq!(
            deposits.len(),
            1,
            "only real Circle testnet USDC is credited"
        );
        assert_eq!(
            deposits[0].money,
            Money::from_minor(Asset::Usdc, 50_000_000)
        );
        assert_eq!(deposits[0].address, muxed);
    }

    #[tokio::test]
    async fn horizon_errors_surface_as_unavailable() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        let result = client(&server).await.latest_height().await;
        assert!(matches!(result, Err(ChainError::Unavailable(_))));
    }

    #[tokio::test]
    async fn rejected_payments_report_horizon_result_codes() {
        let server = MockServer::start().await;
        let signer = payment::LocalTestnetSigner::from_secret(
            stellar_strkey::ed25519::PrivateKey([4; 32])
                .as_unredacted()
                .to_string()
                .as_str(),
            StellarNetwork::Testnet,
        )
        .unwrap();

        Mock::given(method("GET"))
            .and(path(format!("/accounts/{}", signer.account())))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "sequence": "100" })),
            )
            .mount(&server)
            .await;
        // fee_stats is fetched in parallel with sequence; provide a stub
        Mock::given(method("GET"))
            .and(path("/fee_stats"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "fee_charged": { "p50": "100", "p90": "200" }
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/transactions"))
            .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "title": "Transaction Failed",
                "extras": { "result_codes": { "transaction": "tx_failed", "operations": ["op_underfunded"] } }
            })))
            .mount(&server)
            .await;

        let request = PaymentRequest {
            destination: account(2),
            money: Money::parse(Asset::Xlm, "1").unwrap(),
            memo: None,
            use_claimable_balance: false,
        };
        let error = client(&server)
            .await
            .send_payment(&signer, &request)
            .await
            .unwrap_err();
        assert!(
            matches!(&error, ChainError::Rejected(detail) if detail.contains("op_underfunded"))
        );
    }

    /// A transaction with multiple payment operations should credit all of
    /// them and must only hit `GET /transactions/{hash}` once (for the records
    /// whose `join=transactions` inline is absent), exercising the cache.
    #[tokio::test]
    async fn multi_operation_transaction_uses_cache_for_repeated_hash() {
        let server = MockServer::start().await;
        let custody = account(1);
        let muxed = engipay_core::stellar::muxed_deposit_address(&custody, 7).unwrap();
        let tx_hash = "cafebabe";

        Mock::given(method("GET"))
            .and(path("/"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "history_latest_ledger": 200 })),
            )
            .mount(&server)
            .await;

        // Payments page: three operations sharing the same tx_hash, but with
        // the `transaction` field omitted so the client must call
        // `fetch_transaction`.
        Mock::given(method("GET"))
            .and(path(format!("/accounts/{custody}/payments")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "_embedded": { "records": [
                    {
                        "paging_token": "1",
                        "type": "payment",
                        "transaction_hash": tx_hash,
                        "transaction_successful": true,
                        "to": custody,
                        "to_muxed": muxed,
                        "asset_type": "native",
                        "amount": "1.0000000"
                        // no "transaction" key ΓåÆ forces fetch_transaction
                    },
                    {
                        "paging_token": "2",
                        "type": "payment",
                        "transaction_hash": tx_hash,
                        "transaction_successful": true,
                        "to": custody,
                        "to_muxed": muxed,
                        "asset_type": "native",
                        "amount": "2.0000000"
                    },
                    {
                        "paging_token": "3",
                        "type": "payment",
                        "transaction_hash": tx_hash,
                        "transaction_successful": true,
                        "to": custody,
                        "to_muxed": muxed,
                        "asset_type": "native",
                        "amount": "3.0000000"
                    }
                ]}
            })))
            .mount(&server)
            .await;

        // The transaction detail endpoint ΓÇö mounted with an explicit call count
        // so the test verifies it is hit exactly once (cache hit for ops 2 & 3).
        Mock::given(method("GET"))
            .and(path(format!("/transactions/{tx_hash}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "ledger": 198, "successful": true })),
            )
            .expect(1) // must be called exactly once despite three operations
            .mount(&server)
            .await;

        let deposits = client(&server).await.deposits_since(195).await.unwrap();
        assert_eq!(deposits.len(), 3, "all three operations must be credited");

        let total_stroops: i128 = deposits
            .iter()
            .map(|d| {
                d.money
                    .to_network_units(engipay_core::Chain::Stellar)
                    .unwrap()
            })
            .sum();
        assert_eq!(
            total_stroops, 60_000_000,
            "1 + 2 + 3 XLM = 6 XLM = 60_000_000 stroops"
        );

        // Each deposit carries a unique reference (paging_token).
        let refs: std::collections::HashSet<_> = deposits.iter().map(|d| &d.reference).collect();
        assert_eq!(refs.len(), 3);
    }

    /// When `join=transactions` already inlines the transaction, `fetch_transaction`
    /// should not be called at all.
    #[tokio::test]
    async fn joined_transaction_does_not_trigger_extra_fetch() {
        let server = MockServer::start().await;
        let custody = account(1);
        let muxed = engipay_core::stellar::muxed_deposit_address(&custody, 9).unwrap();

        Mock::given(method("GET"))
            .and(path("/"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "history_latest_ledger": 50 })),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/accounts/{custody}/payments")))
            .and(query_param("cursor", (48i64 << 32).to_string()))
            .and(query_param("join", "transactions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "_embedded": { "records": [
                    {
                        "paging_token": "206158434305",
                        "type": "payment",
                        "transaction_hash": "feed",
                        "transaction_successful": true,
                        "to": custody,
                        "to_muxed": muxed,
                        "asset_type": "native",
                        "amount": "4.0000000",
                        "transaction": { "ledger": 48, "successful": true }
                    }
                ]}
            })))
            .mount(&server)
            .await;
        // No mock for GET /transactions/feed ΓÇö if it were called the test would
        // fail with an unexpected request error from wiremock.

        let deposits = client(&server).await.deposits_since(48).await.unwrap();
        assert_eq!(deposits.len(), 1);
        assert_eq!(deposits[0].money, Money::from_minor(Asset::Xlm, 40_000_000));
    }

    // ΓöÇΓöÇ Fee stats tests ΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇ

    #[tokio::test]
    async fn recommended_fee_returns_p90_from_horizon() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/fee_stats"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "fee_charged": { "p50": "100", "p90": "350" }
            })))
            .mount(&server)
            .await;
        let fee = client(&server).await.recommended_fee().await;
        assert_eq!(fee, 350);
    }

    #[tokio::test]
    async fn recommended_fee_falls_back_to_base_fee_when_horizon_is_down() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/fee_stats"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        let fee = client(&server).await.recommended_fee().await;
        assert_eq!(fee, payment::BASE_FEE);
    }

    #[tokio::test]
    async fn recommended_fee_is_at_least_base_fee_even_if_p90_is_lower() {
        let server = MockServer::start().await;
        // Horizon returns a p90 below the minimum (shouldn't happen in practice
        // but the code must be defensive).
        Mock::given(method("GET"))
            .and(path("/fee_stats"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "fee_charged": { "p50": "50", "p90": "50" }
            })))
            .mount(&server)
            .await;
        let fee = client(&server).await.recommended_fee().await;
        assert_eq!(fee, payment::BASE_FEE, "fee must never go below BASE_FEE");
    }

    #[tokio::test]
    async fn recommended_fee_is_capped_at_max_fee() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/fee_stats"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "fee_charged": { "p50": "100", "p90": "5000000" }
            })))
            .mount(&server)
            .await;
        let fee = client(&server).await.recommended_fee().await;
        assert_eq!(fee, payment::MAX_FEE);
    }

    #[tokio::test]
    async fn prepare_payment_signs_without_submitting() {
        use stellar_xdr::{Limits, ReadXdr, TransactionEnvelope};

        let server = MockServer::start().await;
        let signer = payment::LocalTestnetSigner::from_secret(
            stellar_strkey::ed25519::PrivateKey([4; 32])
                .as_unredacted()
                .to_string()
                .as_str(),
            StellarNetwork::Testnet,
        )
        .unwrap();
        Mock::given(method("GET"))
            .and(path(format!("/accounts/{}", signer.account())))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "sequence": "100" })),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/fee_stats"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "fee_charged": { "p50": "100", "p90": "300" }
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/transactions"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;

        let request = PaymentRequest {
            destination: account(2),
            money: Money::parse(Asset::Xlm, "1").unwrap(),
            memo: Some(payment::StellarMemo::Id(7)),
            use_claimable_balance: false,
        };
        let prepared = client(&server)
            .await
            .prepare_payment(&signer, &request)
            .await
            .unwrap();

        let envelope =
            TransactionEnvelope::from_xdr_base64(&prepared.envelope_xdr, Limits::none()).unwrap();
        let TransactionEnvelope::Tx(v1) = envelope else {
            panic!("not a v1 envelope");
        };
        assert_eq!(v1.tx.fee, 300);
        assert_eq!(v1.tx.seq_num.0, 101);
        assert_eq!(v1.tx.memo, stellar_xdr::Memo::Id(7));
        let hash = v1.tx.hash(StellarNetwork::Testnet.network_id()).unwrap();
        assert_eq!(prepared.hash, hex_lower(&hash));
        assert_eq!(prepared.hash.len(), 64);
    }

    /// A fake USDC payment into custody is reported as unsupported with its
    /// sender, asset and amount, and is never returned as a creditable
    /// deposit. The XLM payment on the same page is credited as usual.
    #[tokio::test]
    async fn fake_usdc_is_recorded_as_unsupported_and_never_credited() {
        let server = MockServer::start().await;
        let custody = account(1);
        let sender = account(2);
        let fake_issuer = account(3);
        let muxed = engipay_core::stellar::muxed_deposit_address(&custody, 5).unwrap();

        Mock::given(method("GET"))
            .and(path("/"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "history_latest_ledger": 50 })),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/accounts/{custody}/payments")))
            .and(query_param("join", "transactions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "_embedded": { "records": [
                    {
                        "paging_token": "206158434305",
                        "type": "payment",
                        "transaction_hash": "goodxlm",
                        "transaction_successful": true,
                        "from": sender,
                        "to": custody,
                        "to_muxed": muxed,
                        "asset_type": "native",
                        "amount": "4.0000000",
                        "transaction": { "ledger": 48, "successful": true }
                    },
                    {
                        "paging_token": "206158434306",
                        "type": "payment",
                        "transaction_hash": "fakeusdc",
                        "transaction_successful": true,
                        "from": sender,
                        "to": custody,
                        "asset_type": "credit_alphanum4",
                        "asset_code": "USDC",
                        "asset_issuer": fake_issuer,
                        "amount": "4.0000000",
                        "transaction": { "ledger": 48, "successful": true }
                    }
                ]}
            })))
            .mount(&server)
            .await;

        let client = client(&server).await;

        let deposits = client.deposits_since(48).await.unwrap();
        assert_eq!(deposits.len(), 1, "only the XLM payment is creditable");
        assert_eq!(deposits[0].money, Money::from_minor(Asset::Xlm, 40_000_000));

        let unsupported = client.unsupported_payments_since(48).await.unwrap();
        assert_eq!(
            unsupported.len(),
            1,
            "the fake USDC payment must be recorded exactly once"
        );
        assert_eq!(unsupported[0].reference, "stellar:fakeusdc:206158434306");
        assert_eq!(unsupported[0].sender, sender);
        assert_eq!(unsupported[0].asset_code, "USDC");
        assert_eq!(unsupported[0].asset_issuer, fake_issuer);
        assert_eq!(unsupported[0].amount_stroops, 40_000_000);
        assert!(unsupported[0].counterfeit_usdc);
    }

    #[tokio::test]
    async fn trustlines_are_detected_from_the_sender_balances() {
        let server = MockServer::start().await;
        let sender = account(2);
        let issuer = account(3);

        Mock::given(method("GET"))
            .and(path(format!("/accounts/{sender}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "sequence": "41",
                "balances": [
                    { "balance": "1.0000000", "asset_type": "native" },
                    {
                        "balance": "0.0000000",
                        "asset_type": "credit_alphanum4",
                        "asset_code": "USDC",
                        "asset_issuer": issuer
                    }
                ]
            })))
            .mount(&server)
            .await;

        let client = client(&server).await;
        assert!(client
            .has_trustline(&sender, "USDC", &issuer)
            .await
            .unwrap());
        assert!(!client
            .has_trustline(&sender, "USDC", &account(9))
            .await
            .unwrap());
        assert!(!client
            .has_trustline(&sender, "EURC", &issuer)
            .await
            .unwrap());
    }
}
