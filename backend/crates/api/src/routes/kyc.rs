use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use axum::body::Bytes;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
//! KYC verification session endpoint.
//!
//! ## POST /v1/kyc/session
//! Starts a KYC verification session with the configured provider.
//! The provider's redirect URL is returned so the client can open the
//! hosted identity flow.
//!
//! On a `verified` outcome the tier is raised — never lowered — and the
//! outcome is written to `kyc_sessions` as an audit trail. A `failed` or
//! `pending` outcome leaves the tier unchanged but is still audited.
//!
//! ## GET /v1/kyc/session
//! Returns the caller's latest KYC session: its outcome, the tier it
//! grants, and when it was created. Returns 404 when the caller has no
//! session yet.
//!
//! ## Security
//! - No identity document numbers, images, or biometric data are written to
//!   the audit trail or to logs.
//! - The `provider_ref` is an opaque reference from the provider; its contract
//!   (see [`crate::services::kyc_provider::KycProvider`]) prohibits PII.
//!
//! ## Tier definitions
//! | Tier | Meaning           | Daily limit (default) |
//! |------|-------------------|-----------------------|
//! | 0    | No verification   | 500 USDC              |
//! | 1    | ID verified       | 1 000 USDC            |
//! | 2    | ID + address      | 1 500 USDC            |

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::AppState;
use crate::error::ApiError;
use crate::routes::auth::AuthUser;
use crate::services::kyc_provider::{
    self, AnyProvider, provider_from_env, store_session,
    latest_session, apply_webhook_result,
};

#[derive(Debug, Serialize)]
pub struct KycSessionResponse {
    pub provider_ref: String,
    pub redirect_url: String,
    pub tier: i32,
use crate::services::kyc_provider::{KycError, VerificationOutcome, is_valid_tier};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/kyc/session", get(get_latest_session).post(create_session))
        .route("/kyc/webhook", post(receive_webhook))
}

// ── Response types ────────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
pub struct SessionResponse {
    /// Opaque provider reference. Not a document number; safe to log.
    pub provider_ref: String,
    /// URL for the client to redirect to for the identity flow.
    pub redirect_url: String,
    /// The user's tier after this call.
    pub tier: i32,
    /// "verified", "failed", or "pending".
    pub outcome: String,
}

#[derive(Debug, Serialize)]
pub struct LatestKycSession {
    pub provider_ref: String,
    pub outcome: String,
    pub tier: i32,
    pub tier_before: i32,
    pub created_at: String,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/kyc/session", post(create_session).get(get_session))
        .route("/kyc/sessions", post(create_session).get(get_session))
        .route("/kyc/webhook", post(webhook))
        .route("/kyc/webhooks", post(webhook))
        .route("/kyc/webhooks/:provider", post(webhook_with_provider))
        .route("/webhooks/kyc", post(webhook))
        .route("/webhooks/kyc/:provider", post(webhook_with_provider))
}

async fn create_session(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<KycSessionResponse>, ApiError> {
    let user_id = auth.user_id(state.config.jwt_secret.as_bytes())?;
    let pool = state.database.clone().ok_or(ApiError::DatabaseUnavailable)?;
    let provider = provider_from_env();
    let session = provider
        .create_session(user_id)
        .await
        .map_err(ApiError::from)?;
    store_session(&pool, user_id, &session).await?;
    Ok(Json(KycSessionResponse {
        provider_ref: session.provider_ref,
        redirect_url: session.redirect_url,
        tier: session.tier,
        outcome: session.outcome,
    }))
}

async fn get_session(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<LatestKycSession>, ApiError> {
    let user_id = auth.user_id(state.config.jwt_secret.as_bytes())?;
    let pool = state.database.clone().ok_or(ApiError::DatabaseUnavailable)?;
    let row = latest_session(&pool, user_id).await?;
    match row {
        Some((provider_ref, outcome, tier, tier_before, created_at)) => Ok(Json(LatestKycSession {
            provider_ref,
            outcome,
            tier,
            tier_before,
            created_at,
        })),
        None => Err(ApiError::NotFound),
    }
}

async fn webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    process_webhook_request(state, headers, body, None).await
}

async fn webhook_with_provider(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    process_webhook_request(state, headers, body, Some(provider)).await
}

async fn process_webhook_request(
    state: AppState,
    headers: HeaderMap,
    body: Bytes,
    provider_hint: Option<String>,
) -> Result<StatusCode, ApiError> {
    let pool = state.database.clone().ok_or(ApiError::DatabaseUnavailable)?;
    let provider = provider_from_env();
    // signature verification
    let signature = headers
        .get("x-dojah-signature")
        .or_else(|| headers.get("response-signature"))
        .or_else(|| headers.get("x-signature"))
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    // verify only if secret present
    let secret = std::env::var("DOJAH_WEBHOOK_SECRET")
        .or_else(|_| std::env::var("KYC_WEBHOOK_SECRET"))
        .ok()
        .filter(|s| !s.trim().is_empty());
    if let Some(sec) = secret {
        if !provider.verify_webhook(body.as_ref(), signature) && !kyc_provider::verify_hmac_sha256_hex(sec.as_bytes(), body.as_ref(), signature) {
            // try smile-style not implemented; reject
            return Err(ApiError::Unauthorized("invalid webhook signature".to_string()));
        }
    }
    // If provider mismatch hint, still parse with selected provider.
    let result = provider.parse_webhook(body.as_ref()).map_err(ApiError::from)?;
    let mut result = result;
    if let Some(h) = provider_hint {
        result.provider = h;
    }
    // user_id from payload may be missing; apply updates tier
    apply_webhook_result(&pool, &result).await?;
pub struct LatestSessionResponse {
    /// Opaque provider reference. Not a document number; safe to log.
    pub provider_ref: String,
    /// "verified", "failed", or "pending".
    pub outcome: String,
    /// The tier this session grants (the tier after the session ran).
    pub tier: i32,
    /// The tier the user had before this session ran.
    pub tier_before: i32,
    /// When the session was recorded.
    pub created_at: DateTime<Utc>,
}

// ── Handler ───────────────────────────────────────────────────────────────────

async fn create_session(
    auth: AuthUser,
    State(state): State<AppState>,
) -> Result<(StatusCode, Json<SessionResponse>), ApiError> {
    let user_id = auth.user_id(state.config.jwt_secret.as_bytes())?;
    let db = state
        .database
        .as_ref()
        .ok_or(ApiError::DatabaseUnavailable)?;

    // Fetch the current tier.
    let tier_before: i32 = sqlx::query_scalar("SELECT tier FROM user_profiles WHERE id = $1")
        .bind(user_id.as_uuid())
        .fetch_optional(db)
        .await
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("failed to load profile: {e}")))?
        .ok_or(ApiError::NotFound)?;

    // Start a session with the provider.
    // SECURITY: provider_ref must not contain document numbers or PII.
    let session = state
        .kyc_provider
        .start_session(user_id.as_uuid())
        .map_err(|e| match e {
            KycError::ProviderUnavailable => {
                ApiError::Unavailable("KYC provider is currently unavailable.".to_string())
            }
            KycError::Provider(msg) => {
                ApiError::Internal(anyhow::anyhow!("KYC provider error: {msg}"))
            }
        })?;

    // Determine the new tier.
    let tier_after = match session.outcome {
        VerificationOutcome::Verified { tier } if is_valid_tier(tier) && tier > tier_before => tier,
        _ => tier_before,
    };

    let outcome_str = match session.outcome {
        VerificationOutcome::Verified { .. } => "verified",
        VerificationOutcome::Failed => "failed",
        VerificationOutcome::Pending => "pending",
    };

    // Raise the tier atomically if the outcome is verified to a higher level.
    if tier_after > tier_before {
        // Conditional update: only raises, never lowers, handles concurrency.
        sqlx::query(
            "UPDATE user_profiles SET tier = $2, updated_at = now() \
             WHERE id = $1 AND tier < $2",
        )
        .bind(user_id.as_uuid())
        .bind(tier_after)
        .execute(db)
        .await
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("failed to update tier: {e}")))?;
    }

    // Write audit record. No document numbers or PII — only the opaque ref,
    // the outcome, and the tier before/after.
    sqlx::query(
        "INSERT INTO kyc_sessions \
             (user_id, provider_ref, outcome, tier_before, tier_after) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(user_id.as_uuid())
    .bind(&session.provider_ref)
    .bind(outcome_str)
    .bind(tier_before)
    .bind(tier_after)
    .execute(db)
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("failed to write KYC audit record: {e}")))?;

    // Log outcome without PII.
    tracing::info!(
        user_id = %user_id.as_uuid(),
        provider_ref = %session.provider_ref,
        outcome = %outcome_str,
        tier_before,
        tier_after,
        "KYC session completed"
    );

    Ok((
        StatusCode::CREATED,
        Json(SessionResponse {
            provider_ref: session.provider_ref,
            redirect_url: session.redirect_url,
            tier: tier_after,
            outcome: outcome_str.to_string(),
        }),
    ))
}

// ── Latest session handler ────────────────────────────────────────────────────

async fn get_latest_session(
    auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<LatestSessionResponse>, ApiError> {
    let user_id = auth.user_id(state.config.jwt_secret.as_bytes())?;
    let db = state
        .database
        .as_ref()
        .ok_or(ApiError::DatabaseUnavailable)?;

    let row: Option<(String, String, i32, i32, DateTime<Utc>)> = sqlx::query_as(
        "SELECT provider_ref, outcome, tier_after, tier_before, created_at \
         FROM kyc_sessions \
         WHERE user_id = $1 \
         ORDER BY created_at DESC \
         LIMIT 1",
    )
    .bind(user_id.as_uuid())
    .fetch_optional(db)
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("failed to load KYC session: {e}")))?;

    let (provider_ref, outcome, tier, tier_before, created_at) = row.ok_or(ApiError::NotFound)?;

    Ok(Json(LatestSessionResponse {
        provider_ref,
        outcome,
        tier,
        tier_before,
        created_at,
    }))
}

// ── Webhook handler ───────────────────────────────────────────────────────────

/// Receives a signed webhook from the KYC provider, verifies the signature,
/// deduplicates by provider event id, updates the session outcome, and raises
/// the user tier on a verified result.
///
/// Returns 401 when the signature is invalid, 200 (no body) on success or on
/// a replayed event (idempotent).
async fn receive_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let signature = headers
        .get("x-kyc-signature")
        .and_then(|v| v.to_str().ok());

    let event = match state.kyc_provider.verify_webhook(&body, signature) {
        Ok(Some(e)) => e,
        Ok(None) => return Ok(StatusCode::OK),
        Err(KycError::Provider(_)) => {
            return Err(ApiError::Unauthorized("invalid webhook signature".to_string()));
        }
        Err(e) => {
            return Err(ApiError::Internal(anyhow::anyhow!("KYC webhook error: {e}")));
        }
    };

    let db = state
        .database
        .as_ref()
        .ok_or(ApiError::DatabaseUnavailable)?;

    // Deduplicate: if we have already processed this event id, return 200.
    let already_processed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM kyc_webhook_events WHERE provider_event_id = $1)",
    )
    .bind(&event.event_id)
    .fetch_one(db)
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("failed to check event dedup: {e}")))?;

    if already_processed {
        return Ok(StatusCode::OK);
    }

    // Look up the session by provider_ref to find the user.
    let row: Option<(uuid::Uuid, i32)> = sqlx::query_as(
        "SELECT user_id, tier_after FROM kyc_sessions \
         WHERE provider_ref = $1 \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(&event.provider_ref)
    .fetch_optional(db)
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("failed to look up KYC session: {e}")))?;

    if let Some((user_id, current_tier)) = row {
        let (tier_after, outcome_str) = match event.outcome {
            VerificationOutcome::Verified { tier } if is_valid_tier(tier) && tier > current_tier => {
                (tier, "verified")
            }
            VerificationOutcome::Verified { .. } => (current_tier, "verified"),
            VerificationOutcome::Failed => (current_tier, "failed"),
            VerificationOutcome::Pending => (current_tier, "pending"),
        };

        if tier_after > current_tier {
            sqlx::query(
                "UPDATE user_profiles SET tier = $2, updated_at = now() \
                 WHERE id = $1 AND tier < $2",
            )
            .bind(user_id)
            .bind(tier_after)
            .execute(db)
            .await
            .map_err(|e| ApiError::Internal(anyhow::anyhow!("failed to update tier: {e}")))?;
        }

        sqlx::query(
            "INSERT INTO kyc_sessions \
             (user_id, provider_ref, outcome, tier_before, tier_after) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(user_id)
        .bind(&event.provider_ref)
        .bind(outcome_str)
        .bind(current_tier)
        .bind(tier_after)
        .execute(db)
        .await
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("failed to write webhook audit: {e}")))?;

        tracing::info!(
            %user_id,
            provider_ref = %event.provider_ref,
            event_id = %event.event_id,
            outcome = outcome_str,
            "KYC webhook processed"
        );
    }

    // Record the event id to prevent replay.
    sqlx::query(
        "INSERT INTO kyc_webhook_events (provider_event_id) VALUES ($1) \
         ON CONFLICT DO NOTHING",
    )
    .bind(&event.event_id)
    .execute(db)
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("failed to record webhook event id: {e}")))?;

    Ok(StatusCode::OK)
}
