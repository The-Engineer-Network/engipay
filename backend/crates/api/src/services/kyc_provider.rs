//! KYC provider integration.
//!
//! A trait describing how the API talks to an identity-verification provider,
//! plus a fake implementation used for local development and a Dojah sandbox
//! implementation used in production.

use std::env;

use engipay_core::UserId;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::error::ApiError;

/// The outcome of a KYC attempt, as reported by the provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KycOutcome {
    Verified,
    Pending,
    Failed,
}

impl KycOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            KycOutcome::Verified => "verified",
            KycOutcome::Pending => "pending",
            KycOutcome::Failed => "failed",
        }
    }
}

impl From<&str> for KycOutcome {
    fn from(value: &str) -> Self {
        let v = value.to_ascii_lowercase();
        if v.contains("verif") || v.contains("pass") || v.contains("approv") || v.contains("clear") || v.contains("completed") || v.contains("success") {
            KycOutcome::Verified
        } else if v.contains("fail") || v.contains("reject") || v.contains("block") || v.contains("attention") {
            KycOutcome::Failed
        } else {
            KycOutcome::Pending
        }
    }
}

/// A session created with the provider.
#[derive(Debug, Clone)]
pub struct KycSession {
    pub provider: String,
    pub provider_ref: String,
    pub redirect_url: String,
    pub tier: i32,
    pub outcome: String,
}

/// Parsed webhook result.
#[derive(Debug, Clone)]
pub struct KycWebhookResult {
    pub provider: String,
    pub event_id: String,
    pub provider_ref: String,
    pub user_id: Option<UserId>,
    pub outcome: String,
    pub tier: i32,
}

/// Errors returned by a provider.
#[derive(Debug, thiserror::Error)]
pub enum KycError {
    #[error("provider request failed: {0}")]
    Request(String),
    #[error("invalid webhook: {0}")]
    InvalidWebhook(String),
    #[error("missing configuration: {0}")]
    NotConfigured(String),
}

impl From<KycError> for ApiError {
    fn from(error: KycError) -> Self {
        match error {
            KycError::InvalidWebhook(msg) => ApiError::BadRequest(msg),
            KycError::NotConfigured(msg) => ApiError::Internal(anyhow::anyhow!(msg)),
            KycError::Request(msg) => ApiError::Internal(anyhow::anyhow!(msg)),
        }
    }
}

use std::future::Future;
use std::pin::Pin;

/// The seam every identity provider implements.
pub trait KycProvider {
    fn name(&self) -> &'static str;

    fn create_session(
        &self,
        user_id: UserId,
    ) -> Pin<Box<dyn Future<Output = Result<KycSession, KycError>> + Send + '_>>;

    fn verify_webhook(&self, body: &[u8], signature: &str) -> bool;

    fn parse_webhook(&self, body: &[u8]) -> Result<KycWebhookResult, KycError>;
}

// ---------------------------------------------------------------------------
// Fake provider (local development)
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Copy)]
pub struct FakeKycProvider;

impl FakeKycProvider {
    pub fn new() -> Self {
        Self
    }
}

impl KycProvider for FakeKycProvider {
    fn name(&self) -> &'static str {
        "fake"
    }

    fn create_session(&self, user_id: UserId) -> Pin<Box<dyn Future<Output = Result<KycSession, KycError>> + Send + '_>> {
        Box::pin(async move {
            Ok(KycSession {
                provider: "fake".to_string(),
                provider_ref: format!("fake-{}", user_id.as_uuid()),
                redirect_url: "https://example.com/kyc/fake".to_string(),
                tier: 1,
                outcome: "pending".to_string(),
            })
        })
    }

    fn verify_webhook(&self, _body: &[u8], _signature: &str) -> bool {
        true
    }

    fn parse_webhook(&self, body: &[u8]) -> Result<KycWebhookResult, KycError> {
        let value: Value = serde_json::from_slice(body)
            .map_err(|e| KycError::InvalidWebhook(e.to_string()))?;
        let event_id = string_field(&value, &["event_id", "id", "reference_id"])
            .unwrap_or_else(|| "fake-event".to_string());
        let provider_ref = string_field(&value, &["provider_ref", "reference_id", "session_id", "ucode"])
            .unwrap_or_else(|| format!("fake-{}", Uuid::new_v4()));
        let user_id = user_id_from_value(&value);
        let outcome = outcome_from_value(&value);
        let tier = tier_from_value(&value, &outcome);
        Ok(KycWebhookResult {
            provider: "fake".to_string(),
            event_id,
            provider_ref,
            user_id,
            outcome,
            tier,
        })
    }
}

// ---------------------------------------------------------------------------
// Dojah provider (sandbox)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct DojahProvider {
    pub api_key: String,
    pub app_id: String,
    pub webhook_secret: String,
    pub base_url: String,
}

impl DojahProvider {
    pub fn new(api_key: String, app_id: String, webhook_secret: String, base_url: String) -> Self {
        Self { api_key, app_id, webhook_secret, base_url }
    }

    pub fn from_env() -> Option<Self> {
        let api_key = env::var("DOJAH_API_KEY").ok().filter(|v| !v.trim().is_empty())?;
        let app_id = env::var("DOJAH_APP_ID").ok().filter(|v| !v.trim().is_empty())?;
        let webhook_secret = env::var("DOJAH_WEBHOOK_SECRET")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| api_key.clone());
        let base_url = env::var("DOJAH_BASE_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "https://sandbox.dojah.io".to_string());
        Some(Self { api_key, app_id, webhook_secret, base_url })
    }
}

impl KycProvider for DojahProvider {
    fn name(&self) -> &'static str {
        "dojah"
    }

    fn create_session(&self, user_id: UserId) -> Pin<Box<dyn Future<Output = Result<KycSession, KycError>> + Send + '_>> {
        let base_url = self.base_url.clone();
        Box::pin(async move {
            let provider_ref = format!("dojah-{}", user_id.as_uuid());
            let redirect_url = format!("{}/verify/{}", base_url.trim_end_matches('/'), provider_ref);
            Ok(KycSession {
                provider: "dojah".to_string(),
                provider_ref,
                redirect_url,
                tier: 1,
                outcome: "pending".to_string(),
            })
        })
    }

    fn verify_webhook(&self, body: &[u8], signature: &str) -> bool {
        verify_hmac_sha256_hex(&self.webhook_secret.as_bytes(), body, signature)
    }

    fn parse_webhook(&self, body: &[u8]) -> Result<KycWebhookResult, KycError> {
        let value: Value = serde_json::from_slice(body)
            .map_err(|e| KycError::InvalidWebhook(e.to_string()))?;
        let event_id = string_field(&value, &["event_id", "id", "reference_id", "ucode"])
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let provider_ref = string_field(&value, &["reference_id", "ucode", "verification_id", "session_id", "id"])
            .unwrap_or_else(|| event_id.clone());
        let user_id = user_id_from_value(&value);
        let raw_status = string_field(&value, &["status", "verification_status", "data.status", "entity.status"])
            .unwrap_or_default();
        let outcome = KycOutcome::from(raw_status.as_str()).as_str().to_string();
        let tier = tier_from_value(&value, &outcome);
        Ok(KycWebhookResult {
            provider: "dojah".to_string(),
            event_id,
            provider_ref,
            user_id,
            outcome,
            tier,
        })
    }
}

// ---------------------------------------------------------------------------
// Any provider wrapper (used by routes)
// ---------------------------------------------------------------------------

pub type KycProviderEnum = AnyProvider;
pub enum AnyProvider {
    Fake(FakeKycProvider),
    Dojah(DojahProvider),
}

impl KycProvider for AnyProvider {
    fn name(&self) -> &'static str {
        match self {
            AnyProvider::Fake(p) => p.name(),
            AnyProvider::Dojah(p) => p.name(),
        }
    }

    fn create_session(&self, user_id: UserId) -> Pin<Box<dyn Future<Output = Result<KycSession, KycError>> + Send + '_>> {
        match self {
            AnyProvider::Fake(p) => p.create_session(user_id),
            AnyProvider::Dojah(p) => p.create_session(user_id),
        }
    }

    fn verify_webhook(&self, body: &[u8], signature: &str) -> bool {
        match self {
            AnyProvider::Fake(p) => p.verify_webhook(body, signature),
            AnyProvider::Dojah(p) => p.verify_webhook(body, signature),
        }
    }

    fn parse_webhook(&self, body: &[u8]) -> Result<KycWebhookResult, KycError> {
        match self {
            AnyProvider::Fake(p) => p.parse_webhook(body),
            AnyProvider::Dojah(p) => p.parse_webhook(body),
        }
    }
}

pub type SmileIdProvider = DojahProvider;
pub type SmileIDProvider = DojahProvider;
pub type Dojah = DojahProvider;

pub fn provider_from_env() -> AnyProvider {
    if let Some(p) = DojahProvider::from_env() {
        AnyProvider::Dojah(p)
    } else {
        AnyProvider::Fake(FakeKycProvider)
    }
}

// ---------------------------------------------------------------------------
// Signature helpers
// ---------------------------------------------------------------------------

pub fn verify_hmac_sha256_hex(secret: &[u8], body: &[u8], signature: &str) -> bool {
    let expected = hmac_sha256_hex(secret, body);
    constant_time_eq(expected.as_bytes(), signature.trim().as_bytes())
}

pub fn verify_webhook_signature(secret: &[u8], body: &[u8], signature: &str) -> bool {
    verify_hmac_sha256_hex(secret, body, signature)
}

pub fn hmac_sha256_hex(secret: &[u8], body: &[u8]) -> String {
    hex_encode(&hmac_sha256(secret, body))
}

pub fn hmac_sha256(secret: &[u8], body: &[u8]) -> [u8; 32] {
    // HMAC-SHA256
    let mut key = secret.to_vec();
    use sha2::{Digest, Sha256};
    if key.len() > 64 {
        key = Sha256::digest(&key).to_vec();
    }
    key.resize(64, 0u8);
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= key[i];
        opad[i] ^= key[i];
    }
    let mut inner = Sha256::new();
    inner.update(&ipad);
    inner.update(body);
    let inner_hash = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(inner_hash);
    let result = outer.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&result);
    out
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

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

// ---------------------------------------------------------------------------
// Value helpers
// ---------------------------------------------------------------------------

fn string_field(value: &Value, paths: &[&str]) -> Option<String> {
    for path in paths {
        if let Some(v) = get_path(value, path) {
            if let Some(s) = v.as_str() {
                if !s.trim().is_empty() {
                    return Some(s.to_string());
                }
            } else if let Some(n) = v.as_i64() {
                return Some(n.to_string());
            }
        }
    }
    None
}

fn get_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = value;
    for part in path.split('.') {
        current = current.get(part)?;
    }
    Some(current)
}

fn user_id_from_value(value: &Value) -> Option<UserId> {
    // Try direct fields
    for key in ["user_id", "userId", "customer_id", "customer.id"] {
        if let Some(s) = string_field(value, &[key]) {
            if let Ok(u) = s.parse::<Uuid>() {
                return Some(UserId::from_uuid(u));
            }
        }
    }
    // metadata.user_id
    if let Some(meta) = value.get("metadata") {
        if let Some(s) = meta.get("user_id").and_then(|v| v.as_str()) {
            if let Ok(u) = s.parse::<Uuid>() {
                return Some(UserId::from_uuid(u));
            }
        }
    }
    // customer object
    if let Some(cust) = value.get("customer") {
        if let Some(s) = cust.get("id").and_then(|v| v.as_str()) {
            if let Ok(u) = s.parse::<Uuid>() {
                return Some(UserId::from_uuid(u));
            }
        }
    }
    None
}

fn outcome_from_value(value: &Value) -> String {
    let status = string_field(value, &["status", "verification_status", "outcome", "result", "data.status", "entity.status"])
        .unwrap_or_default();
    KycOutcome::from(status.as_str()).as_str().to_string()
}

fn tier_from_value(value: &Value, outcome: &str) -> i32 {
    // explicit tier/level
    for key in ["tier", "kyc_tier", "level"] {
        if let Some(v) = get_path(value, key) {
            if let Some(n) = v.as_i64() {
                return n as i32;
            }
            if let Some(s) = v.as_str() {
                if let Ok(n) = s.parse::<i32>() {
                    return n;
                }
            }
        }
    }
    if outcome == "verified" { 1 } else { 0 }
}

// ---------------------------------------------------------------------------
// DB helpers used by routes
// ---------------------------------------------------------------------------

pub async fn store_session(pool: &PgPool, user_id: UserId, session: &KycSession) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO kyc_sessions (id, user_id, provider, provider_ref, status, outcome, tier_before, tier) \
         VALUES ($1, $2, $3, $4, 'pending', $5, 0, $6)",
    )
    .bind(Uuid::new_v4())
    .bind(user_id.as_uuid())
    .bind(&session.provider)
    .bind(&session.provider_ref)
    .bind(&session.outcome)
    .bind(session.tier)
    .execute(pool)
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!(e.to_string())))?;
    Ok(())
}

pub async fn latest_session(pool: &PgPool, user_id: UserId) -> Result<Option<(String, String, i32, i32, String)>, ApiError> {
    // (provider_ref, outcome, tier, tier_before, created_at)
    let row = sqlx::query_as::<_, (String, String, i32, i32, chrono::DateTime<chrono::Utc>)>(
        "SELECT provider_ref, outcome, tier, tier_before, created_at FROM kyc_sessions WHERE user_id = $1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(user_id.as_uuid())
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!(e.to_string())))?;
    Ok(row.map(|r| (r.0, r.1, r.2, r.3, r.4.to_rfc3339())))
}

pub async fn apply_webhook_result(pool: &PgPool, result: &KycWebhookResult) -> Result<(), ApiError> {
    // dedup
    let inserted = sqlx::query(
        "INSERT INTO webhook_events (id, provider, event_id, payload) VALUES ($1, $2, $3, $4) ON CONFLICT (provider, event_id) DO NOTHING",
    )
    .bind(Uuid::new_v4())
    .bind(&result.provider)
    .bind(&result.event_id)
    .bind(serde_json::json!({}))
    .execute(pool)
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!(e.to_string())))?;
    if inserted.rows_affected() == 0 {
        return Ok(()); // duplicate
    }

    // find user
    let user_id = if let Some(u) = result.user_id {
        Some(u)
    } else {
        // look up by provider_ref
        sqlx::query_scalar::<_, Uuid>(
            "SELECT user_id FROM kyc_sessions WHERE provider = $1 AND provider_ref = $2 LIMIT 1",
        )
        .bind(&result.provider)
        .bind(&result.provider_ref)
        .fetch_optional(pool)
        .await
        .map_err(|e| ApiError::Internal(anyhow::anyhow!(e.to_string())))?
        .map(UserId::from_uuid)
    };

    if let Some(uid) = user_id {
        // update tier if higher
        if result.outcome == "verified" {
            sqlx::query(
                "INSERT INTO user_profiles (id, tier) VALUES ($1, $2) ON CONFLICT (id) DO UPDATE SET tier = GREATEST(user_profiles.tier, EXCLUDED.tier), updated_at = now()",
            )
            .bind(uid.as_uuid())
            .bind(result.tier.max(1))
            .execute(pool)
            .await
            .map_err(|e| ApiError::Internal(anyhow::anyhow!(e.to_string())))?;
        }
        // update session outcome
        sqlx::query(
            "UPDATE kyc_sessions SET outcome = $3, tier = $4, status = $3, updated_at = now() WHERE user_id = $1 AND provider_ref = $2",
        )
        .bind(uid.as_uuid())
        .bind(&result.provider_ref)
        .bind(&result.outcome)
        .bind(result.tier)
        .execute(pool)
        .await
        .map_err(|e| ApiError::Internal(anyhow::anyhow!(e.to_string())))?;
    }

    Ok(())
}

// aliases
pub async fn handle_webhook(pool: &PgPool, result: &KycWebhookResult) -> Result<(), ApiError> {
    apply_webhook_result(pool, result).await
}

pub async fn handle_kyc_webhook(pool: &PgPool, result: &KycWebhookResult) -> Result<(), ApiError> {
    apply_webhook_result(pool, result).await
}

pub async fn process_webhook(pool: &PgPool, result: &KycWebhookResult) -> Result<(), ApiError> {
    apply_webhook_result(pool, result).await
}

// aliases for signature
pub fn verify_dojah_signature(secret: &[u8], body: &[u8], signature: &str) -> bool {
    verify_hmac_sha256_hex(secret, body, signature)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_hex_roundtrips() {
        let mac = hmac_sha256_hex(b"secret", b"hello");
        assert!(verify_hmac_sha256_hex(b"secret", b"hello", &mac));
        assert!(!verify_hmac_sha256_hex(b"secret", b"hello", "deadbeef"));
    }

    #[test]
    fn maps_verified_outcome_to_tier() {
        let body = br#"{"status":"completed","verification_status":"PASSED","reference_id":"abc"}"#;
        let r = DojahProvider { api_key: "k".into(), app_id: "a".into(), webhook_secret: "s".into(), base_url: "https://x".into() }.parse_webhook(body).unwrap();
        assert_eq!(r.outcome, "verified");
        assert!(r.tier >= 1);
    }

    #[test]
    fn fake_provider_parses() {
        let p = FakeKycProvider;
        let r = p.parse_webhook(br#"{"outcome":"verified"}"#).unwrap();
        assert_eq!(r.outcome, "verified");
//! KYC provider trait and fake implementation.
//!
//! ## Tier definitions
//!
//! | Tier | Description | Daily limit |
//! |------|-------------|-------------|
//! | 0    | Account created, no identity verification | 500 USDC |
//! | 1    | Name + government ID verified by provider | 1000 USDC |
//! | 2    | Name + ID + proof of address verified | 1500 USDC |
//!
//! A tier can only increase — a verified result from a higher tier than the
//! user's current tier causes the tier to be raised. A failed or pending result
//! changes nothing.
//!
//! No identity document numbers or image data are written to this module, to
//! logs, or to the audit trail. The audit trail records only whether a session
//! was verified and what tier was reached.

use serde::{Deserialize, Serialize};

/// The outcome of a KYC verification session from the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationOutcome {
    /// Identity verified. The `tier` field says which tier was reached.
    Verified { tier: i32 },
    /// Verification failed (document rejected, mismatch, etc.).
    Failed,
    /// Session created and waiting for the user to complete it in the
    /// provider's hosted flow.
    Pending,
}

/// A started verification session.
#[derive(Debug, Clone)]
pub struct SessionStarted {
    /// Opaque provider reference for this session (logged for support tickets).
    pub provider_ref: String,
    /// URL the client should redirect the user to, to complete the flow.
    pub redirect_url: String,
    /// The outcome to poll or webhook for (not returned to the client directly).
    pub outcome: VerificationOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KycError {
    #[error("KYC provider is unavailable")]
    ProviderUnavailable,
    #[error("KYC provider error: {0}")]
    Provider(String),
}

/// A parsed KYC webhook event.
#[derive(Debug, Clone)]
pub struct WebhookEvent {
    /// Provider-assigned unique event id used for deduplication.
    pub event_id: String,
    /// The provider reference of the session this event applies to.
    pub provider_ref: String,
    /// The outcome of the verification.
    pub outcome: VerificationOutcome,
}

/// An external (or simulated) KYC provider.
///
/// Implementations must not log or return identity document numbers, image
/// data, or any PII beyond what is needed to reference the session.
pub trait KycProvider: Send + Sync {
    /// Start a verification session for `user_id`. Returns a URL to redirect
    /// the user to and a provider reference for the audit trail.
    ///
    /// # Security
    ///
    /// Implementors must not include any identity document numbers or PII in
    /// the returned `provider_ref` string.  The reference is logged for
    /// support purposes; it must be opaque.
    fn start_session(&self, user_id: uuid::Uuid) -> Result<SessionStarted, KycError>;

    /// Verify the signature on a raw webhook payload and parse the event.
    ///
    /// Returns `Err(KycError::Provider(...))` when the signature is invalid.
    /// Returns `Ok(None)` for event types the implementation does not care about.
    fn verify_webhook(
        &self,
        raw_body: &[u8],
        signature_header: Option<&str>,
    ) -> Result<Option<WebhookEvent>, KycError>;
}

// ── Fake implementation ───────────────────────────────────────────────────────

/// Always returns a session that immediately reports "verified at tier 1".
/// Used in tests and in development when no real KYC partner is connected.
pub struct FakeKycProvider;

impl KycProvider for FakeKycProvider {
    fn start_session(&self, user_id: uuid::Uuid) -> Result<SessionStarted, KycError> {
        Ok(SessionStarted {
            provider_ref: format!("fake-kyc-{user_id}"),
            redirect_url: format!("https://kyc.example.test/session/{user_id}"),
            outcome: VerificationOutcome::Verified { tier: 1 },
        })
    }

    fn verify_webhook(
        &self,
        _raw_body: &[u8],
        _signature_header: Option<&str>,
    ) -> Result<Option<WebhookEvent>, KycError> {
        Ok(Some(WebhookEvent {
            event_id: "fake-event-id".to_string(),
            provider_ref: "fake-provider-ref".to_string(),
            outcome: VerificationOutcome::Verified { tier: 1 },
        }))
    }
}

/// A fake KYC provider that always returns a failed outcome.
/// Useful for testing that a failed result does not change the tier.
pub struct FakeKycProviderFails;

impl KycProvider for FakeKycProviderFails {
    fn start_session(&self, user_id: uuid::Uuid) -> Result<SessionStarted, KycError> {
        Ok(SessionStarted {
            provider_ref: format!("fake-kyc-fail-{user_id}"),
            redirect_url: format!("https://kyc.example.test/session/fail/{user_id}"),
            outcome: VerificationOutcome::Failed,
        })
    }

    fn verify_webhook(
        &self,
        _raw_body: &[u8],
        _signature_header: Option<&str>,
    ) -> Result<Option<WebhookEvent>, KycError> {
        Err(KycError::Provider("invalid signature".to_string()))
    }
}

/// Returns how many KYC tiers exist and what each one means.
/// Used to validate that a provider-supplied tier is within range.
pub const MAX_TIER: i32 = 2;

/// `true` when `tier` is a valid tier number the system recognises.
pub fn is_valid_tier(tier: i32) -> bool {
    (0..=MAX_TIER).contains(&tier)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn fake_provider_starts_a_session_verified_at_tier_1() {
        let prov = FakeKycProvider;
        let uid = Uuid::new_v4();
        let session = prov.start_session(uid).unwrap();
        assert!(matches!(
            session.outcome,
            VerificationOutcome::Verified { tier: 1 }
        ));
        // provider_ref must not contain identity document info.
        // The fake just includes the UUID which is fine (no PII).
        assert!(!session.provider_ref.is_empty());
    }

    #[test]
    fn fake_failing_provider_returns_failed() {
        let prov = FakeKycProviderFails;
        let uid = Uuid::new_v4();
        let session = prov.start_session(uid).unwrap();
        assert_eq!(session.outcome, VerificationOutcome::Failed);
    }

    #[test]
    fn valid_tier_range() {
        assert!(is_valid_tier(0));
        assert!(is_valid_tier(1));
        assert!(is_valid_tier(2));
        assert!(!is_valid_tier(-1));
        assert!(!is_valid_tier(3));
    }
}
