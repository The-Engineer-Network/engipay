use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use axum::body::Bytes;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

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
    Ok(StatusCode::OK)
}
