use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;
use thiserror::Error;
use uuid::Uuid;

/// Errors returned by payout partner operations.
#[derive(Debug, Error)]
pub enum PayoutError {
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error("unsupported currency: {0}")]
    UnsupportedCurrency(String),
    #[error("unsupported payout method: {0}")]
    UnsupportedMethod(String),
    #[error("payout not found: {0}")]
    NotFound(String),
    #[error("webhook verification failed: {0}")]
    WebhookVerification(String),
    #[error("provider error: {0}")]
    Provider(String),
    #[error("internal error: {0}")]
    Internal(String),
}

/// Payout status mapped to the order states in PLAN.md.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PayoutStatus {
    /// Payout is being processed by the provider.
    Processing,
    /// Payout completed and funds were delivered.
    Completed,
    /// Payout failed and no funds were delivered.
    Failed,
    /// Payout was refunded back to the sender.
    Refunded,
}

impl PayoutStatus {
    /// Returns true if this status is terminal.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            PayoutStatus::Completed | PayoutStatus::Failed | PayoutStatus::Refunded
        )
    }
}

/// A quote for a payout, including fees and the amount the recipient receives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayoutQuote {
    /// Currency of the payout (e.g. "GHS").
    pub currency: String,
    /// Amount the recipient will receive, in minor units of `currency`.
    pub amount_minor: i64,
    /// Fee charged for the payout, in minor units of `currency`.
    pub fee_minor: i64,
    /// Total amount debited from the sender, in minor units of `currency`.
    pub total_minor: i64,
    /// When this quote expires.
    pub expires_at: DateTime<Utc>,
}

/// A request to create a payout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayoutRequest {
    /// Client-supplied idempotency key. Repeated requests with the same key
    /// must return the same payout result.
    pub idempotency_key: String,
    /// Currency of the payout (e.g. "GHS").
    pub currency: String,
    /// Amount to pay out, in minor units of `currency`.
    pub amount_minor: i64,
    /// Mobile money (or other) destination number.
    pub destination: String,
    /// Payout method, e.g. "mobile_money".
    pub method: String,
    /// Optional provider-specific network, e.g. "mtn", "vodafone", "airteltigo".
    pub network: Option<String>,
    /// Optional human-readable reference.
    pub reference: Option<String>,
}

/// The result of creating or fetching a payout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayoutResult {
    /// Provider-assigned payout identifier.
    pub payout_id: String,
    /// Current status of the payout.
    pub status: PayoutStatus,
    /// Currency of the payout.
    pub currency: String,
    /// Amount paid out, in minor units of `currency`.
    pub amount_minor: i64,
    /// Fee charged, in minor units of `currency`.
    pub fee_minor: i64,
    /// Idempotency key supplied when the payout was created.
    pub idempotency_key: String,
    /// Optional provider message, e.g. failure reason.
    pub message: Option<String>,
    /// When the payout was created.
    pub created_at: DateTime<Utc>,
    /// When the payout was last updated.
    pub updated_at: DateTime<Utc>,
}

/// A webhook event delivered by a payout partner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayoutWebhookEvent {
    /// Provider-assigned payout identifier.
    pub payout_id: String,
    /// Status reported by the provider.
    pub status: PayoutStatus,
    /// Optional provider message, e.g. failure reason.
    pub message: Option<String>,
    /// When the event occurred.
    pub occurred_at: DateTime<Utc>,
}

/// Provider-agnostic interface for payout partners.
#[async_trait]
pub trait PayoutPartner: Send + Sync {
    /// Returns a quote for paying out `amount_minor` in `currency` via `method`.
    async fn quote(
        &self,
        currency: &str,
        amount_minor: i64,
        method: &str,
    ) -> Result<PayoutQuote, PayoutError>;

    /// Creates a payout. Must honour `request.idempotency_key`.
    async fn create_payout(&self, request: PayoutRequest) -> Result<PayoutResult, PayoutError>;

    /// Fetches the current status of a payout by provider payout id.
    async fn get_status(&self, payout_id: &str) -> Result<PayoutResult, PayoutError>;

    /// Verifies a webhook payload and signature, returning the parsed event.
    async fn verify_webhook(
        &self,
        payload: &[u8],
        signature: &str,
    ) -> Result<PayoutWebhookEvent, PayoutError>;
}

/// In-memory fake payout partner for tests.
#[derive(Debug, Default)]
pub struct FakePayoutPartner {
    state: Mutex<FakeState>,
}

#[derive(Debug, Default)]
struct FakeState {
    payouts: HashMap<String, PayoutResult>,
    by_idempotency_key: HashMap<String, String>,
    webhook_secret: String,
}

impl FakePayoutPartner {
    /// Creates a new fake partner with the given webhook secret.
    pub fn new(webhook_secret: impl Into<String>) -> Self {
        Self {
            state: Mutex::new(FakeState {
                webhook_secret: webhook_secret.into(),
                ..Default::default()
            }),
        }
    }

    /// Returns all payouts created so far, in creation order.
    pub fn created_payouts(&self) -> Vec<PayoutResult> {
        let state = self.state.lock().expect("fake payout state poisoned");
        let mut payouts: Vec<_> = state.payouts.values().cloned().collect();
        payouts.sort_by_key(|p| p.created_at);
        payouts
    }

    /// Drives a payout to a new status, as if the provider reported it.
    pub fn set_status(
        &self,
        payout_id: &str,
        status: PayoutStatus,
        message: Option<String>,
    ) -> Result<PayoutResult, PayoutError> {
        let mut state = self.state.lock().expect("fake payout state poisoned");
        let payout = state
            .payouts
            .get_mut(payout_id)
            .ok_or_else(|| PayoutError::NotFound(payout_id.to_string()))?;
        payout.status = status;
        payout.message = message;
        payout.updated_at = Utc::now();
        Ok(payout.clone())
    }

    /// Builds a signed webhook payload for a payout, for use in tests.
    pub fn sign_webhook(&self, event: &PayoutWebhookEvent) -> Result<(Vec<u8>, String), PayoutError> {
        let state = self.state.lock().expect("fake payout state poisoned");
        let payload = serde_json::to_vec(event)
            .map_err(|e| PayoutError::Internal(format!("failed to serialize event: {e}")))?;
        let signature = fake_signature(&state.webhook_secret, &payload);
        Ok((payload, signature))
    }
}

fn fake_signature(secret: &str, payload: &[u8]) -> String {
    // Simple deterministic signature for tests: secret + payload length + bytes.
    let mut sig = String::from(secret);
    sig.push(':');
    sig.push_str(&payload.len().to_string());
    sig.push(':');
    for b in payload {
        sig.push_str(&format!("{b:02x}"));
    }
    sig
}

#[async_trait]
impl PayoutPartner for FakePayoutPartner {
    async fn quote(
        &self,
        currency: &str,
        amount_minor: i64,
        method: &str,
    ) -> Result<PayoutQuote, PayoutError> {
        if currency != "GHS" {
            return Err(PayoutError::UnsupportedCurrency(currency.to_string()));
        }
        if method != "mobile_money" {
            return Err(PayoutError::UnsupportedMethod(method.to_string()));
        }
        if amount_minor <= 0 {
            return Err(PayoutError::InvalidRequest(
                "amount must be positive".to_string(),
            ));
        }
        let fee_minor = (amount_minor / 100).max(1);
        Ok(PayoutQuote {
            currency: currency.to_string(),
            amount_minor,
            fee_minor,
            total_minor: amount_minor + fee_minor,
            expires_at: Utc::now() + chrono::Duration::minutes(10),
        })
    }

    async fn create_payout(&self, request: PayoutRequest) -> Result<PayoutResult, PayoutError> {
        if request.currency != "GHS" {
            return Err(PayoutError::UnsupportedCurrency(request.currency));
        }
        if request.method != "mobile_money" {
            return Err(PayoutError::UnsupportedMethod(request.method));
        }
        if request.amount_minor <= 0 {
            return Err(PayoutError::InvalidRequest(
                "amount must be positive".to_string(),
            ));
        }
        if request.destination.trim().is_empty() {
            return Err(PayoutError::InvalidRequest(
                "destination is required".to_string(),
            ));
        }

        let mut state = self.state.lock().expect("fake payout state poisoned");
        if let Some(existing_id) = state.by_idempotency_key.get(&request.idempotency_key) {
            if let Some(existing) = state.payouts.get(existing_id) {
                return Ok(existing.clone());
            }
        }

        let now = Utc::now();
        let fee_minor = (request.amount_minor / 100).max(1);
        let payout_id = format!("fake_{}", Uuid::new_v4());
        let result = PayoutResult {
            payout_id: payout_id.clone(),
            status: PayoutStatus::Processing,
            currency: request.currency,
            amount_minor: request.amount_minor,
            fee_minor,
            idempotency_key: request.idempotency_key.clone(),
            message: None,
            created_at: now,
            updated_at: now,
        };
        state
            .by_idempotency_key
            .insert(request.idempotency_key, payout_id.clone());
        state.payouts.insert(payout_id, result.clone());
        Ok(result)
    }

    async fn get_status(&self, payout_id: &str) -> Result<PayoutResult, PayoutError> {
        let state = self.state.lock().expect("fake payout state poisoned");
        state
            .payouts
            .get(payout_id)
            .cloned()
            .ok_or_else(|| PayoutError::NotFound(payout_id.to_string()))
    }

    async fn verify_webhook(
        &self,
        payload: &[u8],
        signature: &str,
    ) -> Result<PayoutWebhookEvent, PayoutError> {
        let state = self.state.lock().expect("fake payout state poisoned");
        let expected = fake_signature(&state.webhook_secret, payload);
        if signature != expected {
            return Err(PayoutError::WebhookVerification(
                "signature mismatch".to_string(),
            ));
        }
        serde_json::from_slice(payload)
            .map_err(|e| PayoutError::WebhookVerification(format!("invalid payload: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ghs_request(idempotency_key: &str) -> PayoutRequest {
        PayoutRequest {
            idempotency_key: idempotency_key.to_string(),
            currency: "GHS".to_string(),
            amount_minor: 10_000,
            destination: "0244000000".to_string(),
            method: "mobile_money".to_string(),
            network: Some("mtn".to_string()),
            reference: Some("order-123".to_string()),
        }
    }

    #[tokio::test]
    async fn quote_create_status_and_webhook_through_trait() {
        let partner: Box<dyn PayoutPartner> = Box::new(FakePayoutPartner::new("secret"));

        let quote = partner
            .quote("GHS", 10_000, "mobile_money")
            .await
            .expect("quote should succeed");
        assert_eq!(quote.currency, "GHS");
        assert_eq!(quote.amount_minor, 10_000);
        assert_eq!(quote.total_minor, quote.amount_minor + quote.fee_minor);

        let created = partner
            .create_payout(ghs_request("idem-1"))
            .await
            .expect("create should succeed");
        assert_eq!(created.status, PayoutStatus::Processing);
        assert_eq!(created.currency, "GHS");
        assert_eq!(created.amount_minor, 10_000);

        let fetched = partner
            .get_status(&created.payout_id)
            .await
            .expect("status lookup should succeed");
        assert_eq!(fetched, created);

        let event = PayoutWebhookEvent {
            payout_id: created.payout_id.clone(),
            status: PayoutStatus::Completed,
            message: None,
            occurred_at: Utc::now(),
        };
        let (payload, signature) = FakePayoutPartner::new("secret")
            .sign_webhook(&event)
            .expect("signing should succeed");

        let verified = partner
            .verify_webhook(&payload, &signature)
            .await
            .expect("webhook should verify");
        assert_eq!(verified, event);
    }

    #[tokio::test]
    async fn create_payout_honours_idempotency_key() {
        let partner = FakePayoutPartner::new("secret");

        let first = partner
            .create_payout(ghs_request("idem-dup"))
            .await
            .expect("first create should succeed");
        let second = partner
            .create_payout(ghs_request("idem-dup"))
            .await
            .expect("second create should succeed");

        assert_eq!(first.payout_id, second.payout_id);
        assert_eq!(partner.created_payouts().len(), 1);
    }

    #[tokio::test]
    async fn status_transitions_are_driven_by_tests() {
        let partner = FakePayoutPartner::new("secret");
        let created = partner
            .create_payout(ghs_request("idem-status"))
            .await
            .expect("create should succeed");

        let completed = partner
            .set_status(&created.payout_id, PayoutStatus::Completed, None)
            .expect("set_status should succeed");
        assert_eq!(completed.status, PayoutStatus::Completed);
        assert!(completed.status.is_terminal());

        let fetched = partner
            .get_status(&created.payout_id)
            .await
            .expect("status lookup should succeed");
        assert_eq!(fetched.status, PayoutStatus::Completed);
    }

    #[tokio::test]
    async fn webhook_verification_rejects_bad_signature() {
        let partner = FakePayoutPartner::new("secret");
        let event = PayoutWebhookEvent {
            payout_id: "fake_123".to_string(),
            status: PayoutStatus::Failed,
            message: Some("insufficient funds".to_string()),
            occurred_at: Utc::now(),
        };
        let (payload, _) = partner.sign_webhook(&event).expect("signing should succeed");

        let err = partner
            .verify_webhook(&payload, "wrong-signature")
            .await
            .expect_err("bad signature should fail");
        assert!(matches!(err, PayoutError::WebhookVerification(_)));
    }

    #[tokio::test]
    async fn rejects_unsupported_currency_and_method() {
        let partner = FakePayoutPartner::new("secret");

        let err = partner
            .quote("USD", 10_000, "mobile_money")
            .await
            .expect_err("USD should be unsupported");
        assert!(matches!(err, PayoutError::UnsupportedCurrency(_)));

        let err = partner
            .quote("GHS", 10_000, "bank_transfer")
            .await
            .expect_err("bank transfer should be unsupported");
        assert!(matches!(err, PayoutError::UnsupportedMethod(_)));
    }
}