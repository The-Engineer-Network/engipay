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

// ── Country-specific tiers ────────────────────────────────────────────────────

/// A country the platform supports. KYC tiers and accepted identity documents
/// differ per country.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Country {
    /// Nigeria — BVN / NIN.
    NG,
    /// Ghana — Ghana Card.
    GH,
    /// Kenya — National ID.
    KE,
}

impl Country {
    /// The ISO 3166-1 alpha-2 code for this country.
    pub fn code(self) -> &'static str {
        match self {
            Country::NG => "NG",
            Country::GH => "GH",
            Country::KE => "KE",
        }
    }

    /// Parse a country from its ISO 3166-1 alpha-2 code (case-insensitive).
    pub fn from_code(code: &str) -> Option<Self> {
        match code.to_ascii_uppercase().as_str() {
            "NG" => Some(Country::NG),
            "GH" => Some(Country::GH),
            "KE" => Some(Country::KE),
            _ => None,
        }
    }

    /// The identity documents accepted for this country.
    pub fn accepted_documents(self) -> &'static [&'static str] {
        match self {
            Country::NG => &["BVN", "NIN"],
            Country::GH => &["Ghana Card"],
            Country::KE => &["National ID"],
        }
    }
}

/// The definition of a single KYC tier for a country.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TierDefinition {
    /// The tier number (0 = unverified).
    pub tier: i32,
    /// Human-readable description of what the tier requires.
    pub description: &'static str,
    /// Identity documents accepted at this tier.
    pub accepted_documents: &'static [&'static str],
}

/// The tier definitions for a country, indexed by tier number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CountryTiers {
    pub country: Country,
    pub tiers: &'static [TierDefinition],
}

impl CountryTiers {
    /// The maximum tier number for this country.
    pub fn max_tier(&self) -> i32 {
        self.tiers.iter().map(|t| t.tier).max().unwrap_or(0)
    }

    /// Look up the definition for `tier`, if it exists for this country.
    pub fn definition(&self, tier: i32) -> Option<&TierDefinition> {
        self.tiers.iter().find(|t| t.tier == tier)
    }

    /// `true` when `tier` is a valid tier number for this country.
    pub fn is_valid_tier(&self, tier: i32) -> bool {
        self.definition(tier).is_some()
    }
}

const NG_TIERS: &[TierDefinition] = &[
    TierDefinition {
        tier: 0,
        description: "Account created, no identity verification",
        accepted_documents: &[],
    },
    TierDefinition {
        tier: 1,
        description: "Name + government ID verified by provider",
        accepted_documents: &["BVN", "NIN"],
    },
    TierDefinition {
        tier: 2,
        description: "Name + ID + proof of address verified",
        accepted_documents: &["BVN", "NIN"],
    },
];

const GH_TIERS: &[TierDefinition] = &[
    TierDefinition {
        tier: 0,
        description: "Account created, no identity verification",
        accepted_documents: &[],
    },
    TierDefinition {
        tier: 1,
        description: "Name + Ghana Card verified by provider",
        accepted_documents: &["Ghana Card"],
    },
    TierDefinition {
        tier: 2,
        description: "Name + Ghana Card + proof of address verified",
        accepted_documents: &["Ghana Card"],
    },
];

const KE_TIERS: &[TierDefinition] = &[
    TierDefinition {
        tier: 0,
        description: "Account created, no identity verification",
        accepted_documents: &[],
    },
    TierDefinition {
        tier: 1,
        description: "Name + National ID verified by provider",
        accepted_documents: &["National ID"],
    },
    TierDefinition {
        tier: 2,
        description: "Name + National ID + proof of address verified",
        accepted_documents: &["National ID"],
    },
];

/// Look up the tier definitions for `country`.
pub fn tiers_for_country(country: Country) -> CountryTiers {
    let tiers = match country {
        Country::NG => NG_TIERS,
        Country::GH => GH_TIERS,
        Country::KE => KE_TIERS,
    };
    CountryTiers { country, tiers }
}

/// Look up the tier definition for `tier` in `country`, if it exists.
pub fn tier_definition(country: Country, tier: i32) -> Option<TierDefinition> {
    tiers_for_country(country).definition(tier).copied()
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

    #[test]
    fn ghana_tier_1_uses_ghana_card() {
        let def = tier_definition(Country::GH, 1).unwrap();
        assert_eq!(def.accepted_documents, &["Ghana Card"]);
        assert_eq!(Country::GH.accepted_documents(), &["Ghana Card"]);
    }

    #[test]
    fn kenya_tier_1_uses_national_id() {
        let def = tier_definition(Country::KE, 1).unwrap();
        assert_eq!(def.accepted_documents, &["National ID"]);
    }

    #[test]
    fn nigeria_tier_definitions_unchanged() {
        let tiers = tiers_for_country(Country::NG);
        assert_eq!(tiers.max_tier(), MAX_TIER);
        assert_eq!(
            tiers.definition(0).unwrap().description,
            "Account created, no identity verification"
        );
        assert_eq!(
            tiers.definition(1).unwrap().description,
            "Name + government ID verified by provider"
        );
        assert_eq!(
            tiers.definition(2).unwrap().description,
            "Name + ID + proof of address verified"
        );
        assert_eq!(tiers.definition(1).unwrap().accepted_documents, &["BVN", "NIN"]);
        assert_eq!(tiers.definition(2).unwrap().accepted_documents, &["BVN", "NIN"]);
        for tier in 0..=MAX_TIER {
            assert!(tiers.is_valid_tier(tier));
        }
        assert!(!tiers.is_valid_tier(-1));
        assert!(!tiers.is_valid_tier(MAX_TIER + 1));
    }

    #[test]
    fn country_code_round_trip() {
        assert_eq!(Country::from_code("ng"), Some(Country::NG));
        assert_eq!(Country::from_code("GH"), Some(Country::GH));
        assert_eq!(Country::from_code("ke"), Some(Country::KE));
        assert_eq!(Country::from_code("XX"), None);
        assert_eq!(Country::GH.code(), "GH");
    }
}
