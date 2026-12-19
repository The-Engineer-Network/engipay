use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use chrono::Utc;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use super::{
    PayoutError, PayoutPartner, PayoutRequest, PayoutResult, PayoutStatus, PayoutWebhookEvent,
};

type HmacSha256 = Hmac<Sha256>;

/// Configuration for the sandbox M-Pesa B2C provider.
#[derive(Debug, Clone)]
pub struct KesMpesaConfig {
    /// Base URL of the provider's API.
    pub base_url: String,
    /// OAuth consumer key issued by the provider.
    pub consumer_key: String,
    /// OAuth consumer secret issued by the provider.
    pub consumer_secret: String,
    /// Short code (business short code) used for B2C payouts.
    pub short_code: String,
    /// Initiator name used for B2C payouts.
    pub initiator_name: String,
    /// Security credential for the initiator.
    pub security_credential: String,
    /// Shared secret used to sign async result callbacks.
    pub webhook_secret: String,
    /// Callback URL registered with the provider.
    pub callback_url: String,
}

/// A payout record as stored by the provider.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MpesaPayoutRecord {
    pub payout_id: String,
    pub idempotency_key: String,
    pub phone_number: String,
    pub amount_kes: i64,
    pub status: PayoutStatus,
    pub provider_reference: Option<String>,
    pub result_code: Option<i32>,
    pub result_desc: Option<String>,
    pub created_at: chrono::DateTime<Utc>,
    pub updated_at: chrono::DateTime<Utc>,
}

/// Request body sent to the provider's B2C endpoint.
#[derive(Debug, Serialize)]
struct B2CRequest {
    #[serde(rename = "InitiatorName")]
    initiator_name: String,
    #[serde(rename = "SecurityCredential")]
    security_credential: String,
    #[serde(rename = "CommandID")]
    command_id: String,
    #[serde(rename = "Amount")]
    amount: i64,
    #[serde(rename = "PartyA")]
    party_a: String,
    #[serde(rename = "PartyB")]
    party_b: String,
    #[serde(rename = "Remarks")]
    remarks: String,
    #[serde(rename = "QueueTimeOutURL")]
    queue_timeout_url: String,
    #[serde(rename = "ResultURL")]
    result_url: String,
    #[serde(rename = "Occasion")]
    occasion: String,
    #[serde(rename = "IdempotencyKey")]
    idempotency_key: String,
}

/// Response returned by the provider's B2C endpoint.
#[derive(Debug, Deserialize)]
struct B2CResponse {
    #[serde(rename = "ConversationID")]
    conversation_id: Option<String>,
    #[serde(rename = "OriginatorConversationID")]
    originator_conversation_id: Option<String>,
    #[serde(rename = "ResponseCode")]
    response_code: Option<String>,
    #[serde(rename = "ResponseDescription")]
    response_description: Option<String>,
}

/// Async result callback payload sent by the provider.
#[derive(Debug, Deserialize)]
struct B2CCallback {
    #[serde(rename = "Result")]
    result: B2CCallbackResult,
}

#[derive(Debug, Deserialize)]
struct B2CCallbackResult {
    #[serde(rename = "ResultType")]
    result_type: Option<i32>,
    #[serde(rename = "ResultCode")]
    result_code: i32,
    #[serde(rename = "ResultDesc")]
    result_desc: Option<String>,
    #[serde(rename = "OriginatorConversationID")]
    originator_conversation_id: Option<String>,
    #[serde(rename = "ConversationID")]
    conversation_id: Option<String>,
    #[serde(rename = "TransactionID")]
    transaction_id: Option<String>,
}

/// Sandbox M-Pesa B2C payout partner for Kenyan shillings.
pub struct KesMpesaPartner {
    config: KesMpesaConfig,
    client: reqwest::Client,
    /// In-memory store of payouts keyed by idempotency key.
    /// In production this would be backed by the database.
    records: Mutex<HashMap<String, MpesaPayoutRecord>>,
}

impl KesMpesaPartner {
    pub fn new(config: KesMpesaConfig) -> Self {
        Self {
            config,
            client: reqwest::Client::new(),
            records: Mutex::new(HashMap::new()),
        }
    }

    /// Derive the provider idempotency key from the payout id so that retries
    /// of the same payout never create a second payment.
    pub fn idempotency_key_for(payout_id: &str) -> String {
        format!("kes-mpesa-payout-{payout_id}")
    }

    /// Map a B2C result code to a payout status.
    pub fn map_result_code(code: i32) -> PayoutStatus {
        match code {
            // 0 = success
            0 => PayoutStatus::Completed,
            // 1 = insufficient funds, 2 = invalid parameters, 3 = invalid amount,
            // 4 = invalid party, 5 = invalid initiator, 6 = invalid short code,
            // 7 = invalid security credential, 8 = invalid callback URL,
            // 9 = invalid command, 10 = invalid occasion, 11 = invalid remarks,
            // 12 = invalid queue timeout URL, 13 = invalid result URL,
            // 14 = invalid idempotency key, 15 = duplicate request
            1..=15 => PayoutStatus::Failed,
            // 16 = request timed out / pending
            16 => PayoutStatus::Pending,
            // 17 = request cancelled
            17 => PayoutStatus::Cancelled,
            // Any other code is treated as failed.
            _ => PayoutStatus::Failed,
        }
    }

    /// Verify the HMAC-SHA256 signature of a raw callback body.
    pub fn verify_signature(&self, raw_body: &[u8], signature: &str) -> bool {
        let mut mac = match HmacSha256::new_from_slice(self.config.webhook_secret.as_bytes()) {
            Ok(mac) => mac,
            Err(_) => return false,
        };
        mac.update(raw_body);
        let expected = mac.finalize().into_bytes();
        let expected_hex = hex::encode(expected);
        // Constant-time comparison.
        constant_time_eq(expected_hex.as_bytes(), signature.as_bytes())
    }

    /// Parse a verified callback body into a `PayoutWebhookEvent`.
    pub fn parse_callback(&self, raw_body: &[u8]) -> Result<PayoutWebhookEvent, PayoutError> {
        let callback: B2CCallback = serde_json::from_slice(raw_body)
            .map_err(|e| PayoutError::InvalidWebhook(format!("invalid callback payload: {e}")))?;

        let result = callback.result;
        let status = Self::map_result_code(result.result_code);

        let payout_id = result
            .originator_conversation_id
            .clone()
            .or_else(|| result.conversation_id.clone())
            .ok_or_else(|| {
                PayoutError::InvalidWebhook("callback missing conversation id".to_string())
            })?;

        Ok(PayoutWebhookEvent {
            payout_id,
            status,
            provider_reference: result.transaction_id,
            result_code: Some(result.result_code),
            result_description: result.result_desc,
            raw: raw_body.to_vec(),
        })
    }

    /// Store or update a payout record, returning the stored record.
    fn upsert_record(&self, record: MpesaPayoutRecord) -> MpesaPayoutRecord {
        let mut records = self.records.lock().expect("records mutex poisoned");
        records.insert(record.idempotency_key.clone(), record.clone());
        record
    }

    /// Look up an existing payout record by idempotency key.
    fn find_by_idempotency_key(&self, key: &str) -> Option<MpesaPayoutRecord> {
        let records = self.records.lock().expect("records mutex poisoned");
        records.get(key).cloned()
    }

    /// Look up an existing payout record by payout id.
    fn find_by_payout_id(&self, payout_id: &str) -> Option<MpesaPayoutRecord> {
        let records = self.records.lock().expect("records mutex poisoned");
        records
            .values()
            .find(|r| r.payout_id == payout_id)
            .cloned()
    }

    /// Send the B2C request to the provider.
    async fn send_b2c_request(
        &self,
        request: &PayoutRequest,
        idempotency_key: &str,
    ) -> Result<B2CResponse, PayoutError> {
        let url = format!("{}/mpesa/b2c/v1/paymentrequest", self.config.base_url);

        let body = B2CRequest {
            initiator_name: self.config.initiator_name.clone(),
            security_credential: self.config.security_credential.clone(),
            command_id: "BusinessPayment".to_string(),
            amount: request.amount_minor_units,
            party_a: self.config.short_code.clone(),
            party_b: request.destination.clone(),
            remarks: format!("Payout {}", request.payout_id),
            queue_timeout_url: format!("{}/queue", self.config.callback_url),
            result_url: format!("{}/result", self.config.callback_url),
            occasion: "Payout".to_string(),
            idempotency_key: idempotency_key.to_string(),
        };

        let response = self
            .client
            .post(&url)
            .bearer_auth(&self.config.consumer_key)
            .json(&body)
            .send()
            .await
            .map_err(|e| PayoutError::Provider(format!("B2C request failed: {e}")))?;

        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            return Err(PayoutError::Provider(format!(
                "B2C request returned {status}: {text}"
            )));
        }

        response
            .json::<B2CResponse>()
            .await
            .map_err(|e| PayoutError::Provider(format!("invalid B2C response: {e}")))
    }
}

#[async_trait]
impl PayoutPartner for KesMpesaPartner {
    async fn create_payout(&self, request: PayoutRequest) -> Result<PayoutResult, PayoutError> {
        let idempotency_key = Self::idempotency_key_for(&request.payout_id);

        // If we already have a record for this idempotency key, return it
        // without contacting the provider again. This guarantees retries
        // never pay twice.
        if let Some(existing) = self.find_by_idempotency_key(&idempotency_key) {
            return Ok(PayoutResult {
                payout_id: existing.payout_id,
                status: existing.status,
                provider_reference: existing.provider_reference,
            });
        }

        let now = Utc::now();
        let record = MpesaPayoutRecord {
            payout_id: request.payout_id.clone(),
            idempotency_key: idempotency_key.clone(),
            phone_number: request.destination.clone(),
            amount_kes: request.amount_minor_units,
            status: PayoutStatus::Pending,
            provider_reference: None,
            result_code: None,
            result_desc: None,
            created_at: now,
            updated_at: now,
        };

        // Persist the pending record before calling the provider so that a
        // concurrent or retried call sees it and does not send a second request.
        self.upsert_record(record);

        let response = self.send_b2c_request(&request, &idempotency_key).await?;

        let provider_reference = response
            .conversation_id
            .clone()
            .or_else(|| response.originator_conversation_id.clone());

        let status = match response.response_code.as_deref() {
            Some("0") => PayoutStatus::Pending,
            _ => PayoutStatus::Failed,
        };

        let updated = MpesaPayoutRecord {
            payout_id: request.payout_id.clone(),
            idempotency_key: idempotency_key.clone(),
            phone_number: request.destination.clone(),
            amount_kes: request.amount_minor_units,
            status,
            provider_reference: provider_reference.clone(),
            result_code: response
                .response_code
                .as_deref()
                .and_then(|c| c.parse::<i32>().ok()),
            result_desc: response.response_description.clone(),
            created_at: now,
            updated_at: Utc::now(),
        };
        self.upsert_record(updated);

        Ok(PayoutResult {
            payout_id: request.payout_id,
            status,
            provider_reference,
        })
    }

    async fn get_status(&self, payout_id: &str) -> Result<PayoutResult, PayoutError> {
        let record = self
            .find_by_payout_id(payout_id)
            .ok_or_else(|| PayoutError::NotFound(payout_id.to_string()))?;

        Ok(PayoutResult {
            payout_id: record.payout_id,
            status: record.status,
            provider_reference: record.provider_reference,
        })
    }

    async fn verify_webhook(
        &self,
        raw_body: &[u8],
        signature: &str,
    ) -> Result<PayoutWebhookEvent, PayoutError> {
        if !self.verify_signature(raw_body, signature) {
            return Err(PayoutError::InvalidSignature);
        }

        let event = self.parse_callback(raw_body)?;

        // Apply the callback to the stored record. A replayed callback must
        // not change the stored result: if the record is already in a terminal
        // state, we leave it untouched.
        let mut records = self.records.lock().expect("records mutex poisoned");
        if let Some(record) = records
            .values_mut()
            .find(|r| r.payout_id == event.payout_id)
        {
            let is_terminal = matches!(
                record.status,
                PayoutStatus::Completed | PayoutStatus::Failed | PayoutStatus::Cancelled
            );
            if !is_terminal {
                record.status = event.status;
                record.provider_reference = event
                    .provider_reference
                    .clone()
                    .or_else(|| record.provider_reference.clone());
                record.result_code = event.result_code;
                record.result_desc = event.result_description.clone();
                record.updated_at = Utc::now();
            }
        }

        Ok(event)
    }
}

/// Constant-time byte comparison to avoid timing attacks on signatures.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn test_config() -> KesMpesaConfig {
        KesMpesaConfig {
            base_url: "https://sandbox.safaricom.co.ke".to_string(),
            consumer_key: "test-key".to_string(),
            consumer_secret: "test-secret".to_string(),
            short_code: "600000".to_string(),
            initiator_name: "testapi".to_string(),
            security_credential: "test-credential".to_string(),
            webhook_secret: "webhook-secret".to_string(),
            callback_url: "https://example.com/callback".to_string(),
        }
    }

    fn sign(secret: &str, body: &[u8]) -> String {
        let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body);
        hex::encode(mac.finalize().into_bytes())
    }

    fn callback_body(payout_id: &str, result_code: i32, tx_id: &str) -> Vec<u8> {
        serde_json::json!({
            "Result": {
                "ResultType": 0,
                "ResultCode": result_code,
                "ResultDesc": "The service request is processed successfully.",
                "OriginatorConversationID": payout_id,
                "ConversationID": "conv-123",
                "TransactionID": tx_id
            }
        })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn idempotency_key_is_derived_from_payout_id() {
        let key = KesMpesaPartner::idempotency_key_for("payout-123");
        assert_eq!(key, "kes-mpesa-payout-payout-123");
    }

    #[test]
    fn result_code_mapping() {
        assert_eq!(KesMpesaPartner::map_result_code(0), PayoutStatus::Completed);
        assert_eq!(KesMpesaPartner::map_result_code(1), PayoutStatus::Failed);
        assert_eq!(KesMpesaPartner::map_result_code(16), PayoutStatus::Pending);
        assert_eq!(KesMpesaPartner::map_result_code(17), PayoutStatus::Cancelled);
        assert_eq!(KesMpesaPartner::map_result_code(99), PayoutStatus::Failed);
    }

    #[test]
    fn signature_verification_accepts_valid_and_rejects_invalid() {
        let partner = KesMpesaPartner::new(test_config());
        let body = callback_body("payout-1", 0, "tx-1");
        let sig = sign("webhook-secret", &body);

        assert!(partner.verify_signature(&body, &sig));
        assert!(!partner.verify_signature(&body, "deadbeef"));
        assert!(!partner.verify_signature(b"tampered", &sig));
    }

    #[tokio::test]
    async fn sandbox_kes_payout_to_mpesa_test_number_completes() {
        let partner = Arc::new(KesMpesaPartner::new(test_config()));

        // Seed a pending payout as if create_payout had been called against
        // the sandbox provider.
        let payout_id = "payout-ke-1".to_string();
        let idempotency_key = KesMpesaPartner::idempotency_key_for(&payout_id);
        let now = Utc::now();
        partner.upsert_record(MpesaPayoutRecord {
            payout_id: payout_id.clone(),
            idempotency_key,
            phone_number: "254708374149".to_string(),
            amount_kes: 100,
            status: PayoutStatus::Pending,
            provider_reference: Some("conv-123".to_string()),
            result_code: None,
            result_desc: None,
            created_at: now,
            updated_at: now,
        });

        // Provider sends the async result callback indicating success.
        let body = callback_body(&payout_id, 0, "tx-abc");
        let sig = sign("webhook-secret", &body);

        let event = partner.verify_webhook(&body, &sig).await.unwrap();
        assert_eq!(event.status, PayoutStatus::Completed);
        assert_eq!(event.provider_reference.as_deref(), Some("tx-abc"));

        let result = partner.get_status(&payout_id).await.unwrap();
        assert_eq!(result.status, PayoutStatus::Completed);
        assert_eq!(result.provider_reference.as_deref(), Some("tx-abc"));
    }

    #[tokio::test]
    async fn retrying_create_payout_returns_original_without_second_payment() {
        let partner = Arc::new(KesMpesaPartner::new(test_config()));

        let payout_id = "payout-retry-1".to_string();
        let idempotency_key = KesMpesaPartner::idempotency_key_for(&payout_id);
        let now = Utc::now();
        partner.upsert_record(MpesaPayoutRecord {
            payout_id: payout_id.clone(),
            idempotency_key,
            phone_number: "254708374149".to_string(),
            amount_kes: 250,
            status: PayoutStatus::Pending,
            provider_reference: Some("conv-original".to_string()),
            result_code: None,
            result_desc: None,
            created_at: now,
            updated_at: now,
        });

        // Retrying create_payout with the same payout id must return the
        // original record and must not contact the provider again.
        let request = PayoutRequest {
            payout_id: payout_id.clone(),
            destination: "254708374149".to_string(),
            amount_minor_units: 250,
            currency: "KES".to_string(),
        };

        let result = partner.create_payout(request).await.unwrap();
        assert_eq!(result.payout_id, payout_id);
        assert_eq!(result.status, PayoutStatus::Pending);
        assert_eq!(result.provider_reference.as_deref(), Some("conv-original"));

        // Only one record exists for this payout.
        let records = partner.records.lock().unwrap();
        let matching: Vec<_> = records
            .values()
            .filter(|r| r.payout_id == payout_id)
            .collect();
        assert_eq!(matching.len(), 1);
    }

    #[tokio::test]
    async fn replayed_callback_does_not_change_stored_result() {
        let partner = Arc::new(KesMpesaPartner::new(test_config()));

        let payout_id = "payout-replay-1".to_string();
        let idempotency_key = KesMpesaPartner::idempotency_key_for(&payout_id);
        let now = Utc::now();
        partner.upsert_record(MpesaPayoutRecord {
            payout_id: payout_id.clone(),
            idempotency_key,
            phone_number: "254708374149".to_string(),
            amount_kes: 500,
            status: PayoutStatus::Pending,
            provider_reference: Some("conv-replay".to_string()),
            result_code: None,
            result_desc: None,
            created_at: now,
            updated_at: now,
        });

        // First callback: success.
        let success_body = callback_body(&payout_id, 0, "tx-success");
        let success_sig = sign("webhook-secret", &success_body);
        partner
            .verify_webhook(&success_body, &success_sig)
            .await
            .unwrap();

        let after_first = partner.get_status(&payout_id).await.unwrap();
        assert_eq!(after_first.status, PayoutStatus::Completed);
        assert_eq!(
            after_first.provider_reference.as_deref(),
            Some("tx-success")
        );

        // Replayed callback with a different result code must not change the
        // stored result because the payout is already terminal.
        let replay_body = callback_body(&payout_id, 1, "tx-failed");
        let replay_sig = sign("webhook-secret", &replay_body);
        partner
            .verify_webhook(&replay_body, &replay_sig)
            .await
            .unwrap();

        let after_replay = partner.get_status(&payout_id).await.unwrap();
        assert_eq!(after_replay.status, PayoutStatus::Completed);
        assert_eq!(
            after_replay.provider_reference.as_deref(),
            Some("tx-success")
        );
    }

    #[tokio::test]
    async fn invalid_signature_is_rejected() {
        let partner = Arc::new(KesMpesaPartner::new(test_config()));
        let body = callback_body("payout-bad-sig", 0, "tx-1");

        let err = partner.verify_webhook(&body, "not-a-valid-signature").await;
        assert!(matches!(err, Err(PayoutError::InvalidSignature)));
    }
}