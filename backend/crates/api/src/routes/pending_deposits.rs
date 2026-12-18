//! GET /v1/deposits/pending
//!
//! Returns the authenticated user's inbound deposits that have been seen
//! on-chain but not yet credited (waiting for confirmations).
//!
//! The chain watcher writes rows to `pending_deposits` as soon as it sees
//! each transaction, then deletes them once the creditor applies them to the
//! ledger. This endpoint lets the UI show "2 of 2 confirmations" instead of
//! a black hole while the user waits.
//!
//! # Response shape
//!
//! ```json
//! [
//!   {
//!     "reference":              "bitcoin:abc123:0",
//!     "chain":                  "bitcoin",
//!     "asset":                  "BTC",
//!     "amount_minor":           100000,
//!     "amount":                 "0.00100000",
//!     "confirmations":          1,
//!     "required_confirmations": 2,
//!     "first_seen_at":          "2026-06-01T12:00:00Z"
//!   }
//! ]
//! ```

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;

use crate::AppState;
use crate::error::ApiError;
use crate::routes::auth::AuthUser;
use crate::routes::balances::format_minor;

pub fn routes() -> Router<AppState> {
    Router::new().route("/deposits/pending", get(get_pending_deposits))
}

// ── Response types ────────────────────────────────────────────────────────────

/// One deposit that has been observed on-chain but not yet credited.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PendingDeposit {
    /// Stable identifier matching the eventual ledger reference,
    /// e.g. `"bitcoin:<txid>:<vout>"`.
    pub reference: String,
    /// Chain name: `"stellar"`, `"base"`, or `"bitcoin"`.
    pub chain: String,
    /// Asset symbol: `"XLM"`, `"USDC"`, `"BTC"`, or `"ETH"`.
    pub asset: String,
    /// Raw integer in the asset's smallest unit.
    pub amount_minor: i128,
    /// Fixed-decimal string with exactly `asset.decimals()` fractional digits.
    pub amount: String,
    /// Confirmations seen on the last watcher poll.
    pub confirmations: u32,
    /// Confirmations required by this chain before crediting.
    pub required_confirmations: u32,
    /// RFC 3339 timestamp of first observation.
    pub first_seen_at: String,
}

// ── Database row ──────────────────────────────────────────────────────────────

#[derive(Debug, sqlx::FromRow)]
struct PendingDepositRow {
    reference: String,
    chain: String,
    asset: String,
    amount_minor: String,
    confirmations: i32,
    required_confirmations: i32,
    first_seen_at: chrono::DateTime<chrono::Utc>,
}

impl PendingDepositRow {
    fn into_response(self) -> Option<PendingDeposit> {
        let amount_minor: i128 = self.amount_minor.parse().ok()?;
        let asset_enum = self.asset.parse::<engipay_core::Asset>().ok()?;
        let amount = format_minor(asset_enum, amount_minor);
        Some(PendingDeposit {
            reference: self.reference,
            chain: self.chain,
            asset: self.asset,
            amount_minor,
            amount,
            confirmations: self.confirmations.max(0) as u32,
            required_confirmations: self.required_confirmations.max(0) as u32,
            first_seen_at: self.first_seen_at.to_rfc3339(),
        })
    }
}

// ── Handler ───────────────────────────────────────────────────────────────────

/// Returns the authenticated user's pending (unconfirmed) inbound deposits,
/// ordered with the most recently observed first.
async fn get_pending_deposits(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<Vec<PendingDeposit>>, ApiError> {
    let user_id = auth.user_id(state.config.jwt_secret.as_bytes())?;
    let pool = state
        .database
        .clone()
        .ok_or(ApiError::DatabaseUnavailable)?;

    let rows: Vec<PendingDepositRow> = sqlx::query_as(
        r#"
        SELECT reference, chain, asset, amount_minor,
               confirmations, required_confirmations, first_seen_at
        FROM   pending_deposits
        WHERE  user_id = $1
        ORDER  BY first_seen_at DESC
        "#,
    )
    .bind(user_id.as_uuid())
    .fetch_all(&pool)
    .await
    .map_err(|err| ApiError::Internal(anyhow::anyhow!(err.to_string())))?;

    let deposits: Vec<PendingDeposit> = rows
        .into_iter()
        .filter_map(PendingDepositRow::into_response)
        .collect();

    Ok(Json(deposits))
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::Value;
    use tower::ServiceExt;

    use super::PendingDeposit;
    use crate::config::Config;
    use crate::middleware::rate_limit::RateLimiter;
    use crate::{AppState, router};

    fn app() -> axum::Router {
        let config = Config::for_tests();
        router(
            AppState::with_fakes(None, config.clone(), RateLimiter::new()),
            &config,
        )
    }

    // ── Unit tests for PendingDeposit serialisation ───────────────────────────

    #[test]
    fn pending_deposit_serialises_to_expected_shape() {
        let deposit = PendingDeposit {
            reference: "bitcoin:abc123:0".to_string(),
            chain: "bitcoin".to_string(),
            asset: "BTC".to_string(),
            amount_minor: 100_000,
            amount: "0.00100000".to_string(),
            confirmations: 1,
            required_confirmations: 2,
            first_seen_at: "2026-06-01T12:00:00+00:00".to_string(),
        };
        let json = serde_json::to_value(&deposit).unwrap();

        assert_eq!(json["reference"], "bitcoin:abc123:0");
        assert_eq!(json["chain"], "bitcoin");
        assert_eq!(json["asset"], "BTC");
        assert_eq!(json["amount_minor"], 100_000_i64);
        assert_eq!(json["amount"], "0.00100000");
        assert_eq!(json["confirmations"], 1_u32);
        assert_eq!(json["required_confirmations"], 2_u32);
        assert_eq!(json["first_seen_at"], "2026-06-01T12:00:00+00:00");
    }

    #[test]
    fn pending_deposit_confirmations_do_not_exceed_required() {
        // A deposit at exactly required_confirmations would have been credited;
        // the pending table holds only rows below the threshold.
        let deposit = PendingDeposit {
            reference: "base:0xtx:0".to_string(),
            chain: "base".to_string(),
            asset: "USDC".to_string(),
            amount_minor: 10_000_000,
            amount: "1.0000000".to_string(),
            confirmations: 11,
            required_confirmations: 12,
            first_seen_at: "2026-06-01T12:00:00+00:00".to_string(),
        };
        assert!(deposit.confirmations < deposit.required_confirmations);
        let json = serde_json::to_value(&deposit).unwrap();
        assert_eq!(json["confirmations"], 11_u32);
        assert_eq!(json["required_confirmations"], 12_u32);
    }

    // ── HTTP integration tests (no database) ─────────────────────────────────

    #[tokio::test]
    async fn rejects_request_without_bearer_token() {
        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/v1/deposits/pending")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn returns_503_without_database() {
        let config = Config::for_tests();
        let token = crate::auth::jwt::create_token(
            uuid::Uuid::new_v4(),
            "test-wallet".to_string(),
            config.jwt_secret.as_bytes(),
        )
        .unwrap();

        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/v1/deposits/pending")
                    .header("Authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["error"]["code"], "database_unavailable");
    }

    // ── Database integration tests ────────────────────────────────────────────

    async fn test_pool() -> Option<sqlx::PgPool> {
        let url = std::env::var("DATABASE_URL").ok()?;
        let pool = sqlx::PgPool::connect(&url).await.ok()?;
        sqlx::migrate!("../../migrations").run(&pool).await.ok()?;
        Some(pool)
    }

    /// Requires DATABASE_URL: inserts a pending deposit row and asserts the
    /// endpoint returns it with correct fields.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn returns_pending_deposits_for_authenticated_user() {
        let pool = test_pool().await.unwrap();
        let user_id = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO users (id) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(user_id)
            .execute(&pool)
            .await
            .unwrap();

        // Insert a Bitcoin pending deposit for this user.
        let reference = format!("bitcoin:test-tx-{}:0", user_id);
        sqlx::query(
            r#"
            INSERT INTO pending_deposits
                (reference, chain, asset, amount_minor, address,
                 user_id, confirmations, required_confirmations)
            VALUES ($1, 'bitcoin', 'BTC', '100000', 'bc1qtest', $2, 1, 2)
            ON CONFLICT (chain, reference) DO NOTHING
            "#,
        )
        .bind(&reference)
        .bind(user_id)
        .execute(&pool)
        .await
        .unwrap();

        let config = Config::for_tests();
        let state = AppState::with_fakes(Some(pool.clone()), config.clone(), RateLimiter::new());
        let app = router(state, &config);
        let token = crate::auth::jwt::create_token(
            user_id,
            "test-wallet".to_string(),
            config.jwt_secret.as_bytes(),
        )
        .unwrap();

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/deposits/pending")
                    .header("Authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        let arr = json.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["reference"], reference);
        assert_eq!(arr[0]["chain"], "bitcoin");
        assert_eq!(arr[0]["asset"], "BTC");
        assert_eq!(arr[0]["amount_minor"], 100_000_i64);
        assert_eq!(arr[0]["amount"], "0.00100000");
        assert_eq!(arr[0]["confirmations"], 1_u32);
        assert_eq!(arr[0]["required_confirmations"], 2_u32);

        // Cleanup
        sqlx::query("DELETE FROM pending_deposits WHERE reference = $1")
            .bind(&reference)
            .execute(&pool)
            .await
            .unwrap();
    }

    /// Requires DATABASE_URL: a user with no pending deposits gets an empty array.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn returns_empty_array_when_no_pending_deposits() {
        let pool = test_pool().await.unwrap();
        let user_id = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO users (id) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(user_id)
            .execute(&pool)
            .await
            .unwrap();

        let config = Config::for_tests();
        let state = AppState::with_fakes(Some(pool), config.clone(), RateLimiter::new());
        let app = router(state, &config);
        let token = crate::auth::jwt::create_token(
            user_id,
            "test-wallet".to_string(),
            config.jwt_secret.as_bytes(),
        )
        .unwrap();

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/deposits/pending")
                    .header("Authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json, serde_json::json!([]));
    }

    /// Requires DATABASE_URL: pending deposits from a different user are not
    /// returned.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn does_not_return_other_users_deposits() {
        let pool = test_pool().await.unwrap();
        let user_a = uuid::Uuid::new_v4();
        let user_b = uuid::Uuid::new_v4();
        for uid in [user_a, user_b] {
            sqlx::query("INSERT INTO users (id) VALUES ($1) ON CONFLICT DO NOTHING")
                .bind(uid)
                .execute(&pool)
                .await
                .unwrap();
        }

        // Insert a pending deposit for user_b.
        let reference = format!("bitcoin:other-user-tx-{}:0", user_b);
        sqlx::query(
            r#"
            INSERT INTO pending_deposits
                (reference, chain, asset, amount_minor, address,
                 user_id, confirmations, required_confirmations)
            VALUES ($1, 'bitcoin', 'BTC', '50000', 'bc1qother', $2, 0, 2)
            ON CONFLICT (chain, reference) DO NOTHING
            "#,
        )
        .bind(&reference)
        .bind(user_b)
        .execute(&pool)
        .await
        .unwrap();

        let config = Config::for_tests();
        let state = AppState::with_fakes(Some(pool.clone()), config.clone(), RateLimiter::new());
        let app = router(state, &config);
        // Authenticate as user_a — should see nothing.
        let token = crate::auth::jwt::create_token(
            user_a,
            "test-wallet".to_string(),
            config.jwt_secret.as_bytes(),
        )
        .unwrap();

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/deposits/pending")
                    .header("Authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json, serde_json::json!([]));

        // Cleanup
        sqlx::query("DELETE FROM pending_deposits WHERE reference = $1")
            .bind(&reference)
            .execute(&pool)
            .await
            .unwrap();
    }
}
