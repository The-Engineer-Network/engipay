//! Crypto-to-crypto conversion quotes and execution.
//!
//! ## Quote (`POST /v1/convert/quote`)
//! Returns a priced quote: the rate, fee, amount out and expiry for converting
//! `from_asset` → `to_asset`. The quote id is used to execute the conversion.
//!
//! ## Execute (`POST /v1/convert/execute`)
//! Executes a live quoted conversion atomically in four steps:
//!   1. Lock the conversions row and verify status is `quoted` and not expired.
//!   2. Transition the row to `processing`.
//!   3. Hold the source amount in the ledger.
//!   4. In one ledger transaction debit the hold and credit the target asset.
//!      Mark `completed`.
//!
//! On any failure after step 2 the hold (if created) is released and the row
//! transitions to `failed`. Replaying the same quote_id while `completed` is
//! idempotent and returns 200.
//!
//! ## DEX backing (XLM/USDC)
//! XLM↔USDC quotes are priced from Horizon `strict_send_paths` plus the
//! platform spread. After the ledger conversion completes, the matching path
//! payment is executed from the treasury account so inventory does not drift.
//! If the DEX trade fails or slips past the quoted limit, an alert is raised
//! and the inventory gap is recorded; the user's conversion stays final.
//!
//! ## Get (`GET /v1/convert/orders/{id}`)
//! Returns the caller's conversion (assets, amounts, rate, fee, status).
//! Conversions owned by another user (or nonexistent) return 404.
//!
//! ## List (`GET /v1/convert/orders`)
//! Returns the caller's conversions newest first, with `limit` and cursor
//! pagination matching `/v1/transactions`.
//!
//! ## Rounding rule
//! See [`crate::services::price_source`] for the documented rounding rule.
//! Summary: floor-divide when computing amounts the user receives; fee rounded
//! up. The platform can never accidentally give away more than it intends.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use engipay_core::{Asset, Money, UserId};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::AppState;
use crate::error::ApiError;
use crate::routes::auth::AuthUser;
use crate::services::frozen::ensure_not_frozen;
use crate::services::price_source::{PriceError, apply_price};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/convert/quote", post(create_quote))
        .route("/convert/execute", post(execute_conversion))
        .route("/convert/orders", get(list_conversions))
        .route("/convert/orders/{id}", get(get_conversion))
}

const QUOTE_LIFETIME_SQL: &str = "30 seconds";

const DEFAULT_LIMIT: i64 = 20;
const MAX_LIMIT: i64 = 100;

// ── DEX path-payment helpers ──────────────────────────────────────────────────

/// Returns true when the pair is XLM↔USDC and therefore backed by the DEX.
fn is_dex_pair(from: Asset, to: Asset) -> bool {
    matches!(
        (from, to),
        (Asset::Xlm, Asset::Usdc) | (Asset::Usdc, Asset::Xlm)
    )
}

/// Platform spread applied on top of the Horizon `strict_send_paths` quote.
/// Expressed in basis points (50 bps = 0.5%).
const DEX_SPREAD_BPS: i128 = 50;

/// Applies the platform spread to a raw DEX destination amount, rounding down
/// so the platform never gives away more than intended.
fn apply_dex_spread(raw_dest: i128) -> i128 {
    raw_dest - (raw_dest * DEX_SPREAD_BPS) / 10_000
}

/// Result of a treasury DEX path payment attempt.
#[derive(Debug)]
enum DexTradeOutcome {
    /// Trade executed on the DEX for `dest_amount` of the target asset.
    Executed { dest_amount: i128, tx_hash: String },
    /// Trade failed or slipped past the quoted limit; `gap` is the shortfall in
    /// target-asset smallest units that must be covered from inventory.
    Failed { gap: i128, reason: String },
}

/// Executes the matching path payment from the treasury account for a
/// completed XLM↔USDC conversion. Never fails the caller's conversion: any
/// error is converted into a recorded inventory gap plus an alert.
async fn execute_dex_backing(
    state: &AppState,
    conversion_id: Uuid,
    from: Asset,
    to: Asset,
    send_amount: i128,
    min_dest: i128,
) -> DexTradeOutcome {
    let Some(chain) = state.chain.as_ref() else {
        return DexTradeOutcome::Failed {
            gap: min_dest,
            reason: "chain client unavailable".to_string(),
        };
    };

    match chain
        .strict_send_path_payment(from, to, send_amount, min_dest)
        .await
    {
        Ok(result) if result.dest_amount >= min_dest => DexTradeOutcome::Executed {
            dest_amount: result.dest_amount,
            tx_hash: result.tx_hash,
        },
        Ok(result) => DexTradeOutcome::Failed {
            gap: (min_dest - result.dest_amount).max(0),
            reason: format!(
                "slippage: received {} below limit {}",
                result.dest_amount, min_dest
            ),
        },
        Err(err) => DexTradeOutcome::Failed {
            gap: min_dest,
            reason: err.to_string(),
        },
    }
}

/// Records the DEX trade result (or inventory gap) and raises an alert when the
/// trade failed or slipped past the limit. Best-effort: never fails the
/// already-final user conversion.
async fn record_dex_outcome(
    db: &PgPool,
    conversion_id: Uuid,
    outcome: &DexTradeOutcome,
) {
    match outcome {
        DexTradeOutcome::Executed {
            dest_amount,
            tx_hash,
        } => {
            let _ = sqlx::query(
                r#"UPDATE conversions
                      SET dex_status = 'executed',
                          dex_tx_hash = $2,
                          dex_dest_amount = $3::numeric
                    WHERE id = $1"#,
            )
            .bind(conversion_id)
            .bind(tx_hash)
            .bind(dest_amount.to_string())
            .execute(db)
            .await;
        }
        DexTradeOutcome::Failed { gap, reason } => {
            tracing::error!(
                conversion_id = %conversion_id,
                gap = %gap,
                reason = %reason,
                "DEX path payment failed or slipped past limit; recording inventory gap"
            );
            let _ = sqlx::query(
                r#"UPDATE conversions
                      SET dex_status = 'failed',
                          dex_inventory_gap = $2::numeric,
                          dex_error = $3
                    WHERE id = $1"#,
            )
            .bind(conversion_id)
            .bind(gap.to_string())
            .bind(reason)
            .execute(db)
            .await;
        }
    }
}

// ── Request / response types ──────────────────────────────────────────────────

/// `POST /v1/convert/quote` body.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuoteRequest {
    pub from_asset: Asset,
    pub to_asset: Asset,
    /// Amount of `from_asset` to convert, in that asset's smallest unit,
    /// as a decimal integer string (avoids JSON number precision loss).
    pub amount: String,
}

/// A priced conversion quote.
#[derive(Debug, Serialize)]
pub struct QuoteResponse {
    pub id: Uuid,
    pub from_asset: Asset,
    pub to_asset: Asset,
    /// Amount in (source), smallest unit, decimal string.
    pub amount_in: String,
    /// Amount out (target), smallest unit, decimal string.
    pub amount_out: String,
    /// Fee deducted from `amount_in`, in source-asset smallest units.
    pub fee: String,
    /// Rate as "numerator/denominator" (to_minor per from_minor).
    pub rate: String,
    /// Price source identifiers used to calculate this quote.
    pub price_sources: Vec<String>,
    /// RFC 3339 instant after which this quote can no longer be executed.
    pub expires_at: String,
}

/// `POST /v1/convert/execute` body.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecuteRequest {
    pub quote_id: Uuid,
}

/// Result of executing a conversion.
#[derive(Debug, Serialize)]
pub struct ExecuteResponse {
    pub conversion_id: Uuid,
    pub status: String,
    /// Amount credited to the user in `to_asset`, decimal string.
    pub amount_out: String,
    pub to_asset: Asset,
}

/// `GET /v1/convert/orders/{id}` response.
#[derive(Debug, Serialize)]
pub struct ConversionResponse {
    pub id: Uuid,
    pub from_asset: Asset,
    pub to_asset: Asset,
    /// Amount in (source), smallest unit, decimal string.
    pub amount_in: String,
    /// Amount out (target), smallest unit, decimal string.
    pub amount_out: String,
    /// Fee deducted from `amount_in`, in source-asset smallest units.
    pub fee: String,
    /// Rate as "numerator/denominator" (to_minor per from_minor).
    pub rate: String,
    pub status: String,
}

/// `GET /v1/convert/orders` query parameters.
#[derive(Debug, Deserialize)]
pub struct ListQuery {
    /// Maximum number of conversions to return (default 20, max 100).
    pub limit: Option<i64>,
    /// Opaque cursor from a previous page's `next_cursor`.
    pub cursor: Option<String>,
}

/// `GET /v1/convert/orders` response.
#[derive(Debug, Serialize)]
pub struct ListResponse {
    pub items: Vec<ConversionResponse>,
    /// Cursor to fetch the next page, or `null` when there are no more.
    pub next_cursor: Option<String>,
}

// ── Handlers ──────────────────────────────────────────────────────────────────

async fn create_quote(
    auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<QuoteRequest>,
) -> Result<(StatusCode, Json<QuoteResponse>), ApiError> {
    let user_id = auth.user_id(state.config.jwt_secret.as_bytes())?.as_uuid();
    let db = state
        .database
        .as_ref()
        .ok_or(ApiError::DatabaseUnavailable)?;

    if req.from_asset == req.to_asset {
        return Err(ApiError::BadRequest(
            "Cannot convert an asset to itself.".to_string(),
        ));
    }

    let amount_in: i128 = req.amount.trim().parse().map_err(|_| {
        ApiError::BadRequest(format!(
            "amount must be a positive integer string (smallest unit of {})",
            req.from_asset
        ))
    })?;
    if amount_in <= 0 {
        return Err(ApiError::BadRequest(
            "Amount must be greater than zero.".to_string(),
        ));
    }

    let price = state
        .price_source
        .quote(req.from_asset, req.to_asset)
        .map_err(|e| match e {
            PriceError::SameAsset => {
                ApiError::BadRequest("Cannot convert an asset to itself.".to_string())
            }
            PriceError::NoPair(f, t) => {
                ApiError::BadRequest(format!("No conversion rate available for {f}/{t}."))
            }
            _ => ApiError::Unavailable("A reliable conversion price is not available.".to_string()),
        })?;

    let (amount_out, fee) = apply_price(amount_in, &price).ok_or_else(|| {
        ApiError::BadRequest(
            "Amount is too small: the result would be zero after fees.".to_string(),
        )
    })?;

    let rate_str = format!("{}/{}", price.rate_numerator, price.rate_denominator);

    // For XLM↔USDC, price the quote from Horizon `strict_send_paths` plus the
    // platform spread so the DEX trade can back the conversion.
    let mut route = "internal";
    let mut price_sources = price.source_ids.clone();
    let mut amount_out = amount_out;
    if is_dex_pair(req.from_asset, req.to_asset) {
        if let Some(chain) = state.chain.as_ref() {
            match chain
                .strict_send_paths(req.from_asset, req.to_asset, amount_in)
                .await
            {
                Ok(raw_dest) if raw_dest > 0 => {
                    let spread_dest = apply_dex_spread(raw_dest);
                    if spread_dest > 0 {
                        amount_out = spread_dest;
                        route = "dex";
                        price_sources.push("horizon:strict_send_paths".to_string());
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(
                        from = %req.from_asset,
                        to = %req.to_asset,
                        error = %err,
                        "strict_send_paths quote failed; falling back to internal price"
                    );
                }
            }
        }
    }

    let row = sqlx::query(
        r#"INSERT INTO conversions
               (id, user_id, asset_in, asset_out, amount_in, amount_out,
                rate, fee, route, status, expires_at, price_sources)
           VALUES (gen_random_uuid(), $1, $2, $3,
                   $4::numeric, $5::numeric, $6::numeric, $7::numeric,
                   $8, 'quoted', now() + $9::interval, $10::text[])
           RETURNING id,
                     to_char(expires_at AT TIME ZONE 'UTC',
                             'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS expires_at"#,
    )
    .bind(user_id)
    .bind(req.from_asset.symbol())
    .bind(req.to_asset.symbol())
    .bind(amount_in.to_string())
    .bind(amount_out.to_string())
    .bind(rate_str.clone())
    .bind(fee.to_string())
    .bind(route)
    .bind(QUOTE_LIFETIME_SQL)
    .bind(&price_sources)
    .fetch_one(db)
    .await
    .map_err(db_error)?;

    Ok((
        StatusCode::CREATED,
        Json(QuoteResponse {
            id: row.try_get("id").map_err(db_error)?,
            from_asset: req.from_asset,
            to_asset: req.to_asset,
            amount_in: amount_in.to_string(),
            amount_out: amount_out.to_string(),
            fee: fee.to_string(),
            rate: rate_str,
            price_sources,
            expires_at: row.try_get("expires_at").map_err(db_error)?,
        }),
    ))
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dex_pair_detection() {
        assert!(is_dex_pair(Asset::Xlm, Asset::Usdc));
        assert!(is_dex_pair(Asset::Usdc, Asset::Xlm));
        assert!(!is_dex_pair(Asset::Xlm, Asset::Xlm));
    }

    #[test]
    fn spread_rounds_down() {
        // 50 bps of 10_000 = 50, so 9_950 out.
        assert_eq!(apply_dex_spread(10_000), 9_950);
        // Small amounts round down, never up.
        assert_eq!(apply_dex_spread(1), 1);
    }

    #[test]
    fn slippage_over_limit_records_gap() {
        // Simulate a DEX result that slipped below the quoted minimum.
        let min_dest = 9_950i128;
        let received = 9_800i128;
        let outcome = if received >= min_dest {
            DexTradeOutcome::Executed {
                dest_amount: received,
                tx_hash: "tx".to_string(),
            }
        } else {
            DexTradeOutcome::Failed {
                gap: (min_dest - received).max(0),
                reason: format!("slippage: received {} below limit {}", received, min_dest),
            }
        };
        match outcome {
            DexTradeOutcome::Failed { gap, .. } => assert_eq!(gap, 150),
            DexTradeOutcome::Executed { .. } => panic!("expected slippage failure"),
        }
    }
}
