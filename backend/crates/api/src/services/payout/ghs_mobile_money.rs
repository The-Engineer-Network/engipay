use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::services::payout::{
    Currency, Money, PayoutError, PayoutPartner, PayoutQuote, PayoutRequest, PayoutResult,
    PayoutStatus, WebhookEvent,
};

type HmacSha256 = Hmac<Sha256>;

/// Sandbox base URL for the GHS mobile-money provider.
pub const SANDBOX_BASE_URL: &str = "https://sandbox.payout-provider.example";

/// Default GHS/USDC rate used by the sandbox adapter when no live quote is available.
pub const DEFAULT_GHS_PER_USDC: f64 = 15.0;

/// Configuration for the sandbox GHS mobile-money adapter.
#[derive(Debug, Clone)]
pub struct GhsMobileMoneyConfig {
    /// API key issued by the provider.
    pub api_key: String,
    /// Shared secret used to verify webhook signatures.
    pub webhook_secret: String,
    /// Base URL of the provider API (sandbox by default).
    pub base_url: String,
    /// GHS per USDC rate used for sandbox quotes.
    pub ghs_per_usdc: f64,
}

impl GhsMobileMoneyConfig {
    /// Build a sandbox configuration with the given credentials.
    pub fn sandbox(api_key: impl Into<String>, webhook_secret: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            webhook_secret: webhook_secret.into(),
            base_url: SANDBOX_BASE_URL.to_string(),
            ghs_per_usdc: DEFAULT_GHS_PER_USDC,
        }
    }
}

/// Provider status values returned by the GHS mobile-money API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderStatus {
    Pending,
    Processing,
    Successful,
    Failed,
    Reversed,
    Refunded,
}

impl ProviderStatus {
    /// Map a provider status onto the order payout states.
    pub fn to_payout_status(self) -> PayoutStatus {
        match self {
            ProviderStatus::Pending | ProviderStatus::Processing => PayoutStatus::Processing,
            ProviderStatus::Successful => PayoutStatus::Completed,
            ProviderStatus::Failed => PayoutStatus::Failed,
            ProviderStatus::Reversed | ProviderStatus::Refunded => PayoutStatus::Refunded,
        }
    }
}

/// Request body sent to the provider when creating a payout.
#[derive(Debug, Clone, Serialize)]
struct CreatePayoutBody {
    amount: String,
    currency: String,
    recipient_msisdn: String,
    recipient_name: String,
    reference: String,
}

/// Response returned by the provider when creating a payout.
#[derive(Debug, Clone, Deserialize)]
struct CreatePayoutResponse {
    provider_reference: String,
    status: ProviderStatus,
}

/// Response returned by the provider when querying payout status.
#[derive(Debug, Clone, Deserialize)]
struct PayoutStatusResponse {
    provider_reference: String,
    status: ProviderStatus,
}

/// Webhook payload sent by the provider.
#[derive(Debug, Clone, Deserialize)]
struct WebhookPayload {
    provider_reference: String,
    status: ProviderStatus,
    #[serde(default)]
    reason: Option<String>,
}

/// Sandbox adapter for a GHS mobile-money payout provider.
///
/// The adapter keeps an in-memory ledger of payouts so that a sandbox payout
/// can be created and then polled to completion without a live network call.
pub struct GhsMobileMoneyPartner {
    config: GhsMobileMoneyConfig,
    ledger: Mutex<HashMap<String, ProviderStatus>>,
    sequence: Mutex<u64>,
}

impl GhsMobileMoneyPartner {
    /// Create a new sandbox adapter from the given configuration.
    pub fn new(config: GhsMobileMoneyConfig) -> Self {
        Self {
            config,
            ledger: Mutex::new(HashMap::new()),
            sequence: Mutex::new(0),
        }
    }

    /// Create a sandbox adapter with default sandbox credentials.
    pub fn sandbox() -> Self {
        Self::new(GhsMobileMoneyConfig::sandbox(
            "sandbox-api-key",
            "sandbox-webhook-secret",
        ))
    }

    /// Return the configuration used by this adapter.
    pub fn config(&self) -> &GhsMobileMoneyConfig {
        &self.config
    }

    /// Advance a sandbox payout to its terminal state.
    ///
    /// In the sandbox, payouts settle immediately, so this marks the payout as
    /// successful. It is exposed so tests can drive the lifecycle explicitly.
    pub fn settle(&self, provider_reference: &str) -> Result<PayoutStatus, PayoutError> {
        let mut ledger = self
            .ledger
            .lock()
            .map_err(|_| PayoutError::Provider("ledger lock poisoned".to_string()))?;
        let entry = ledger
            .get_mut(provider_reference)
            .ok_or_else(|| PayoutError::NotFound(provider_reference.to_string()))?;
        *entry = ProviderStatus::Successful;
        Ok(entry.to_payout_status())
    }

    /// Mark a sandbox payout as failed.
    pub fn fail(&self, provider_reference: &str) -> Result<PayoutStatus, PayoutError> {
        let mut ledger = self
            .ledger
            .lock()
            .map_err(|_| PayoutError::Provider("ledger lock poisoned".to_string()))?;
        let entry = ledger
            .get_mut(provider_reference)
            .ok_or_else(|| PayoutError::NotFound(provider_reference.to_string()))?;
        *entry = ProviderStatus::Failed;
        Ok(entry.to_payout_status())
    }

    /// Mark a sandbox payout as refunded.
    pub fn refund(&self, provider_reference: &str) -> Result<PayoutStatus, PayoutError> {
        let mut ledger = self
            .ledger
            .lock()
            .map_err(|_| PayoutError::Provider("ledger lock poisoned".to_string()))?;
        let entry = ledger
            .get_mut(provider_reference)
            .ok_or_else(|| PayoutError::NotFound(provider_reference.to_string()))?;
        *entry = ProviderStatus::Refunded;
        Ok(entry.to_payout_status())
    }

    fn next_reference(&self) -> Result<String, PayoutError> {
        let mut sequence = self
            .sequence
            .lock()
            .map_err(|_| PayoutError::Provider("sequence lock poisoned".to_string()))?;
        *sequence += 1;
        Ok(format!("ghs_sbx_{:08}", *sequence))
    }

    fn sign(&self, body: &[u8]) -> Result<String, PayoutError> {
        let mut mac = HmacSha256::new_from_slice(self.config.webhook_secret.as_bytes())
            .map_err(|_| PayoutError::Webhook("invalid webhook secret".to_string()))?;
        mac.update(body);
        let bytes = mac.finalize().into_bytes();
        Ok(hex_encode(&bytes))
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{:02x}", byte));
    }
    out
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[async_trait]
impl PayoutPartner for GhsMobileMoneyPartner {
    async fn quote(&self, request: &PayoutRequest) -> Result<PayoutQuote, PayoutError> {
        if request.currency != Currency::Ghs {
            return Err(PayoutError::UnsupportedCurrency(request.currency));
        }
        if request.amount.amount <= 0.0 {
            return Err(PayoutError::InvalidRequest(
                "payout amount must be positive".to_string(),
            ));
        }
        if request.recipient_msisdn.trim().is_empty() {
            return Err(PayoutError::InvalidRequest(
                "recipient mobile money number is required".to_string(),
            ));
        }

        let rate = self.config.ghs_per_usdc;
        let ghs_amount = request.amount.amount * rate;
        let fee = ghs_amount * 0.01;

        Ok(PayoutQuote {
            source_amount: request.amount.clone(),
            target_amount: Money {
                amount: ghs_amount,
                currency: Currency::Ghs,
            },
            rate,
            fee: Some(Money {
                amount: fee,
                currency: Currency::Ghs,
            }),
            expires_at: Utc::now() + chrono::Duration::minutes(5),
        })
    }

    async fn create_payout(&self, request: &PayoutRequest) -> Result<PayoutResult, PayoutError> {
        let quote = self.quote(request).await?;
        let provider_reference = self.next_reference()?;

        // Build the sandbox request body. The sandbox adapter does not perform a
        // live network call; the body is validated and recorded in the ledger.
        let body = CreatePayoutBody {
            amount: format!("{:.2}", quote.target_amount.amount),
            currency: "GHS".to_string(),
            recipient_msisdn: request.recipient_msisdn.clone(),
            recipient_name: request.recipient_name.clone(),
            reference: request.reference.clone(),
        };
        let _serialized = serde_json::to_string(&body)
            .map_err(|e| PayoutError::Provider(format!("failed to serialize request: {e}")))?;

        let response = CreatePayoutResponse {
            provider_reference: provider_reference.clone(),
            status: ProviderStatus::Processing,
        };

        {
            let mut ledger = self
                .ledger
                .lock()
                .map_err(|_| PayoutError::Provider("ledger lock poisoned".to_string()))?;
            ledger.insert(response.provider_reference.clone(), response.status);
        }

        Ok(PayoutResult {
            provider_reference: response.provider_reference,
            status: response.status.to_payout_status(),
            amount: quote.target_amount,
            created_at: Utc::now(),
        })
    }

    async fn get_status(&self, provider_reference: &str) -> Result<PayoutStatus, PayoutError> {
        let ledger = self
            .ledger
            .lock()
            .map_err(|_| PayoutError::Provider("ledger lock poisoned".to_string()))?;
        let status = ledger
            .get(provider_reference)
            .ok_or_else(|| PayoutError::NotFound(provider_reference.to_string()))?;
        let response = PayoutStatusResponse {
            provider_reference: provider_reference.to_string(),
            status: *status,
        };
        Ok(response.status.to_payout_status())
    }

    async fn verify_webhook(
        &self,
        raw_body: &[u8],
        signature: &str,
    ) -> Result<WebhookEvent, PayoutError> {
        let expected = self.sign(raw_body)?;
        if !constant_time_eq(&expected, signature) {
            return Err(PayoutError::Webhook("invalid signature".to_string()));
        }

        let payload: WebhookPayload = serde_json::from_slice(raw_body)
            .map_err(|e| PayoutError::Webhook(format!("invalid payload: {e}")))?;

        Ok(WebhookEvent {
            provider_reference: payload.provider_reference,
            status: payload.status.to_payout_status(),
            reason: payload.reason,
            received_at: Utc::now(),
        })
    }
}

/// In-memory fake partner used by tests to prove the trait is provider-agnostic.
#[derive(Debug, Default)]
pub struct FakePayoutPartner {
    ledger: Mutex<HashMap<String, PayoutStatus>>,
    sequence: Mutex<u64>,
    webhook_secret: String,
}

impl FakePayoutPartner {
    /// Create a fake partner with the given webhook secret.
    pub fn new(webhook_secret: impl Into<String>) -> Self {
        Self {
            ledger: Mutex::new(HashMap::new()),
            sequence: Mutex::new(0),
            webhook_secret: webhook_secret.into(),
        }
    }

    /// Force a payout into a given status.
    pub fn set_status(
        &self,
        provider_reference: &str,
        status: PayoutStatus,
    ) -> Result<(), PayoutError> {
        let mut ledger = self
            .ledger
            .lock()
            .map_err(|_| PayoutError::Provider("ledger lock poisoned".to_string()))?;
        if !ledger.contains_key(provider_reference) {
            return Err(PayoutError::NotFound(provider_reference.to_string()));
        }
        ledger.insert(provider_reference.to_string(), status);
        Ok(())
    }

    /// Sign a raw webhook body with the fake partner's secret.
    pub fn sign_webhook(&self, raw_body: &[u8]) -> Result<String, PayoutError> {
        let mut mac = HmacSha256::new_from_slice(self.webhook_secret.as_bytes())
            .map_err(|_| PayoutError::Webhook("invalid webhook secret".to_string()))?;
        mac.update(raw_body);
        Ok(hex_encode(&mac.finalize().into_bytes()))
    }
}

#[async_trait]
impl PayoutPartner for FakePayoutPartner {
    async fn quote(&self, request: &PayoutRequest) -> Result<PayoutQuote, PayoutError> {
        if request.amount.amount <= 0.0 {
            return Err(PayoutError::InvalidRequest(
                "payout amount must be positive".to_string(),
            ));
        }
        let rate = 1.0;
        Ok(PayoutQuote {
            source_amount: request.amount.clone(),
            target_amount: Money {
                amount: request.amount.amount * rate,
                currency: request.currency,
            },
            rate,
            fee: None,
            expires_at: Utc::now() + chrono::Duration::minutes(5),
        })
    }

    async fn create_payout(&self, request: &PayoutRequest) -> Result<PayoutResult, PayoutError> {
        let quote = self.quote(request).await?;
        let mut sequence = self
            .sequence
            .lock()
            .map_err(|_| PayoutError::Provider("sequence lock poisoned".to_string()))?;
        *sequence += 1;
        let provider_reference = format!("fake_{:08}", *sequence);
        drop(sequence);

        {
            let mut ledger = self
                .ledger
                .lock()
                .map_err(|_| PayoutError::Provider("ledger lock poisoned".to_string()))?;
            ledger.insert(provider_reference.clone(), PayoutStatus::Processing);
        }

        Ok(PayoutResult {
            provider_reference,
            status: PayoutStatus::Processing,
            amount: quote.target_amount,
            created_at: Utc::now(),
        })
    }

    async fn get_status(&self, provider_reference: &str) -> Result<PayoutStatus, PayoutError> {
        let ledger = self
            .ledger
            .lock()
            .map_err(|_| PayoutError::Provider("ledger lock poisoned".to_string()))?;
        ledger
            .get(provider_reference)
            .copied()
            .ok_or_else(|| PayoutError::NotFound(provider_reference.to_string()))
    }

    async fn verify_webhook(
        &self,
        raw_body: &[u8],
        signature: &str,
    ) -> Result<WebhookEvent, PayoutError> {
        let expected = self.sign_webhook(raw_body)?;
        if !constant_time_eq(&expected, signature) {
            return Err(PayoutError::Webhook("invalid signature".to_string()));
        }
        let payload: WebhookPayload = serde_json::from_slice(raw_body)
            .map_err(|e| PayoutError::Webhook(format!("invalid payload: {e}")))?;
        Ok(WebhookEvent {
            provider_reference: payload.provider_reference,
            status: payload.status.to_payout_status(),
            reason: payload.reason,
            received_at: Utc::now(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ghs_request(amount: f64) -> PayoutRequest {
        PayoutRequest {
            amount: Money {
                amount,
                currency: Currency::Ghs,
            },
            recipient_msisdn: "233240000000".to_string(),
            recipient_name: "Ama Mensah".to_string(),
            reference: "order_123".to_string(),
        }
    }

    #[tokio::test]
    async fn sandbox_ghs_payout_completes_through_trait() {
        let partner = GhsMobileMoneyPartner::sandbox();
        let request = ghs_request(150.0);

        let quote = partner.quote(&request).await.expect("quote succeeds");
        assert_eq!(quote.target_amount.currency, Currency::Ghs);
        assert!(quote.target_amount.amount > 0.0);
        assert!(quote.rate > 0.0);

        let created = partner
            .create_payout(&request)
            .await
            .expect("payout created");
        assert_eq!(created.status, PayoutStatus::Processing);
        assert!(!created.provider_reference.is_empty());

        let status = partner
            .get_status(&created.provider_reference)
            .await
            .expect("status available");
        assert_eq!(status, PayoutStatus::Processing);

        partner
            .settle(&created.provider_reference)
            .expect("payout settles");

        let status = partner
            .get_status(&created.provider_reference)
            .await
            .expect("status available");
        assert_eq!(status, PayoutStatus::Completed);
    }

    #[tokio::test]
    async fn sandbox_rejects_non_ghs_currency() {
        let partner = GhsMobileMoneyPartner::sandbox();
        let request = PayoutRequest {
            amount: Money {
                amount: 10.0,
                currency: Currency::Usdc,
            },
            recipient_msisdn: "233240000000".to_string(),
            recipient_name: "Ama Mensah".to_string(),
            reference: "order_124".to_string(),
        };

        let err = partner.quote(&request).await.unwrap_err();
        assert!(matches!(err, PayoutError::UnsupportedCurrency(Currency::Usdc)));
    }

    #[tokio::test]
    async fn provider_statuses_map_to_order_states() {
        assert_eq!(
            ProviderStatus::Pending.to_payout_status(),
            PayoutStatus::Processing
        );
        assert_eq!(
            ProviderStatus::Processing.to_payout_status(),
            PayoutStatus::Processing
        );
        assert_eq!(
            ProviderStatus::Successful.to_payout_status(),
            PayoutStatus::Completed
        );
        assert_eq!(
            ProviderStatus::Failed.to_payout_status(),
            PayoutStatus::Failed
        );
        assert_eq!(
            ProviderStatus::Reversed.to_payout_status(),
            PayoutStatus::Refunded
        );
        assert_eq!(
            ProviderStatus::Refunded.to_payout_status(),
            PayoutStatus::Refunded
        );
    }

    #[tokio::test]
    async fn sandbox_webhook_verification_accepts_valid_signature() {
        let partner = GhsMobileMoneyPartner::sandbox();
        let body = br#"{"provider_reference":"ghs_sbx_00000001","status":"successful"}"#;
        let signature = partner.sign(body).expect("signs body");

        let event = partner
            .verify_webhook(body, &signature)
            .await
            .expect("webhook verified");
        assert_eq!(event.provider_reference, "ghs_sbx_00000001");
        assert_eq!(event.status, PayoutStatus::Completed);
    }

    #[tokio::test]
    async fn sandbox_webhook_verification_rejects_bad_signature() {
        let partner = GhsMobileMoneyPartner::sandbox();
        let body = br#"{"provider_reference":"ghs_sbx_00000001","status":"successful"}"#;

        let err = partner
            .verify_webhook(body, "deadbeef")
            .await
            .unwrap_err();
        assert!(matches!(err, PayoutError::Webhook(_)));
    }

    #[tokio::test]
    async fn fake_partner_is_provider_agnostic() {
        let partner = FakePayoutPartner::new("test-secret");
        let request = ghs_request(100.0);

        let quote = partner.quote(&request).await.expect("quote succeeds");
        assert_eq!(quote.target_amount.currency, Currency::Ghs);

        let created = partner
            .create_payout(&request)
            .await
            .expect("payout created");
        assert_eq!(created.status, PayoutStatus::Processing);

        partner
            .set_status(&created.provider_reference, PayoutStatus::Completed)
            .expect("status updated");

        let status = partner
            .get_status(&created.provider_reference)
            .await
            .expect("status available");
        assert_eq!(status, PayoutStatus::Completed);
    }

    #[tokio::test]
    async fn fake_partner_webhook_round_trip() {
        let partner = FakePayoutPartner::new("test-secret");
        let body = br#"{"provider_reference":"fake_00000001","status":"failed","reason":"insufficient funds"}"#;
        let signature = partner.sign_webhook(body).expect("signs body");

        let event = partner
            .verify_webhook(body, &signature)
            .await
            .expect("webhook verified");
        assert_eq!(event.provider_reference, "fake_00000001");
        assert_eq!(event.status, PayoutStatus::Failed);
        assert_eq!(event.reason.as_deref(), Some("insufficient funds"));
    }

    #[tokio::test]
    async fn unknown_reference_returns_not_found() {
        let partner = FakePayoutPartner::new("test-secret");
        let err = partner.get_status("missing").await.unwrap_err();
        assert!(matches!(err, PayoutError::NotFound(_)));
    }
}