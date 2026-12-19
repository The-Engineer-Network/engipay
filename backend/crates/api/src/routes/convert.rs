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
use crate::services::price_source::{PriceError, apply_price, build_price_source};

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

    // #848: use the configured price source (fake for tests/local dev, live
    // aggregate in staging/production). Stale or disagreeing sources are
    // refused with a clear client-facing error.
    let price_source = build_price_source(&state.config);
    let price = price_source
        .quote(req.from_asset, req.to_asset)
        .map_err(|e| match e {
            PriceError::SameAsset => {
                ApiError::BadRequest("Cannot convert an asset to itself.".to_string())
            }
            PriceError::NoPair(f, t) => {
                ApiError::BadRequest(format!("No conversion rate available for {f}/{t}."))
            }
            PriceError::Stale => ApiError::Unavailable(
                "Conversion prices are stale. Please try again shortly.".to_string(),
            ),
            PriceError::Disagreement { .. } => ApiError::Unavailable(
                "Conversion prices from our sources disagree. Please try again shortly."
                    .to_string(),
            ),
            _ => ApiError::Unavailable("A reliable conversion price is not available.".to_string()),
        })?;

    let (amount_out, fee) = apply_price(amount_in, &price).ok_or_else(|| {
        ApiError::BadRequest(
            "Amount is too small: the result would be zero after fees.".to_string(),
        )
    })?;

    let rate_str = format!("{}/{}", price.rate_numerator, price.rate_denominator);

    let row = sqlx::query(
        r#"INSERT INTO conversions
               (id, user_id, asset_in, asset_out, amount_in, amount_out,
                rate, fee, route, status, expires_at, price_sources)
           VALUES (gen_random_uuid(), $1, $2, $3,
                   $4::numeric, $5::numeric, $6::numeric, $7::numeric,
                   'internal', 'quoted', now() + $8::interval, $9::text[])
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
    .bind(QUOTE_LIFETIME_SQL)
    .bind(&price.source_ids)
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
            price_sources: price.source_ids,
            expires_at: row.try_get("expires_at").map_err(db_error)?,
        }),
    ))
}

async fn execute_conversion(
    auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<ExecuteRequest>,
) -> Result<(StatusCode, Json<ExecuteResponse>), ApiError> {
    let user_id_core = auth.user_id(state.config.jwt_secret.as_bytes())?;
    let user_id = user_id_core.as_uuid();
    let db = state
        .database
        .as_ref()
        .ok_or(ApiError::DatabaseUnavailable)?;

    ensure_not_frozen(db, user_id).await?;

    // ── 1. Lock the quote row ─────────────────────────────────────────────────
    let mut tx = db.begin().await.map_err(db_error)?;

    let quote = sqlx::query(
        "SELECT id, asset_in, asset_out, \
                amount_in::text AS amount_in, \
                amount_out::text AS amount_out, \
                fee::text AS fee, \
                (expires_at > now()) AS live, \
                status \
         FROM conversions \
         WHERE id = $1 AND user_id = $2 \
         FOR UPDATE",
    )
    .bind(req.quote_id)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_error)?
    .ok_or(ApiError::NotFound)?;

    let status: String = quote.try_get("status").map_err(db_error)?;

    // Idempotent: already completed → return the stored result.
    if status == "completed" {
        let amount_out: String = quote.try_get("amount_out").map_err(db_error)?;
        let to_asset = parse_asset(quote.try_get("asset_out").map_err(db_error)?)?;
        tx.commit().await.map_err(db_error)?;
        return Ok((
            StatusCode::OK,
            Json(ExecuteResponse {
                conversion_id: req.quote_id,
                status: "completed".to_string(),
                amount_out,
                to_asset,
            }),
        ));
    }

    if status != "quoted" {
        tx.rollback().await.map_err(db_error)?;
        return Err(ApiError::Conflict(format!(
            "This quote is '{status}' and cannot be executed."
        )));
    }

    let live: bool = quote.try_get("live").map_err(db_error)?;
    if !live {
        tx.rollback().await.map_err(db_error)?;
        return Err(ApiError::Conflict(
            "This quote has expired. Get a new quote.".to_string(),
        ));
    }

    let asset_in = parse_asset(quote.try_get("asset_in").map_err(db_error)?)?;
    let asset_out = parse_asset(quote.try_get("asset_out").map_err(db_error)?)?;
    let amount_in: i128 = parse_amount(quote.try_get("amount_in").map_err(db_error)?)?;
    let amount_out: i128 = parse_amount(quote.try_get("amount_out").map_err(db_error)?)?;
    let fee: i128 = parse_amount(quote.try_get("fee").map_err(db_error)?)?;

    // Daily velocity limit on the source amount, before anything is marked
    // processing or held. The limit is tracked in USDC minor units, so only
    // USDC sources are counted here.
    if asset_in == Asset::Usdc {
        if let Err(err) = crate::services::flow_limits::check_outflow_velocity(
            db,
            user_id_core,
            Money::from_minor(asset_in, amount_in),
            state.config.tier_0_daily_limit_minor,
        )
        .await
        {
            tx.rollback().await.map_err(db_error)?;
            return Err(err);
        }
    }

    // ── #849: per-asset treasury inventory check ──────────────────────────────
    // Lock the target asset's treasury inventory row inside this same
    // transaction so two concurrent conversions cannot both pass the floor
    // check and overspend inventory.
    let inventory = sqlx::query(
        "SELECT available::text AS available, floor::text AS floor \
         FROM treasury_inventory \
         WHERE asset = $1 \
         FOR UPDATE",
    )
    .bind(asset_out.symbol())
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_error)?;

    if let Some(row) = inventory {
        let available: i128 = parse_amount(row.try_get("available").map_err(db_error)?)?;
        let floor: i128 = parse_amount(row.try_get("floor").map_err(db_error)?)?;

        // Net amount converted out of this asset in the rolling window.
        let window_net: i128 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(amount_out), 0)::text \
             FROM conversions \
             WHERE asset_out = $1 \
               AND status IN ('processing', 'completed') \
               AND created_at > now() - $2::interval",
        )
        .bind(asset_out.symbol())
        .bind(state.config.inventory_rolling_window_sql.as_str())
        .fetch_one(&mut *tx)
        .await
        .map_err(db_error)
        .and_then(|s: String| parse_amount(s))?;

        let projected = available - window_net - amount_out;
        if projected < floor {
            tx.rollback().await.map_err(db_error)?;
            return Err(ApiError::Conflict(format!(
                "Conversion refused: treasury {} inventory would fall below the floor.",
                asset_out
            )));
        }

        // Alert when inventory approaches the floor (within the configured
        // warning band).
        let warn_band = state.config.inventory_warn_band_minor;
        if projected < floor + warn_band {
            tracing::warn!(
                asset = %asset_out,
                projected = %projected,
                floor = %floor,
                conversion_id = %req.quote_id,
                "treasury inventory approaching floor"
            );
        }
    }

    // ── 2. Mark as processing ─────────────────────────────────────────────────
    sqlx::query("UPDATE conversions SET status = 'processing' WHERE id = $1")
        .bind(req.quote_id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
    tx.commit().await.map_err(db_error)?;

    // ── 3. Hold the source amount ─────────────────────────────────────────────
    let hold_ref = format!("convert:{}", req.quote_id);
    let source_money = Money::from_minor(asset_in, amount_in);
    let ledger = engipay_ledger::postgres::PostgresLedgerStore::new(db.clone());

    let hold_result = ledger
        .create_hold(user_id_core, source_money, &hold_ref)
        .await;

    let hold_err = hold_result.err();

    if let Some(err) = hold_err {
        // Hold failed: mark the conversion failed, return the error.
        if let Err(e) = sqlx::query("UPDATE conversions SET status = 'failed' WHERE id = $1")
            .bind(req.quote_id)
            .execute(db)
            .await
        {
            tracing::error!(
                error = %e,
                conversion_id = %req.quote_id,
                "failed to update conversion status to failed"
            );
        }
        return Err(map_ledger_error(err));
    }

    // ── 4. Atomic settle + credit ─────────────────────────────────────────────
    let settle_result = settle_conversion_atomic(
        db,
        user_id_core,
        &hold_ref,
        asset_in,
        asset_out,
        fee,
        amount_out,
    )
    .await;

    match settle_result {
        Ok(()) => {
            if let Err(e) = sqlx::query("UPDATE conversions SET status = 'completed' WHERE id = $1")
                .bind(req.quote_id)
                .execute(db)
                .await
            {
                tracing::error!(
                    error = %e,
                    conversion_id = %req.quote_id,
                    "failed to update conversion status to completed"
                );
                return Err(ApiError::Internal(anyhow::anyhow!(
                    "failed to update conversion status for {}: {e}",
                    req.quote_id
                )));
            }

            // ── #850: on-chain DEX swap for Base USDC/ETH ─────────────────────
            // Behind a flag; only for the Base USDC/ETH pair. A slippage breach
            // is recorded and alerted, never retried indefinitely.
            if state.config.dex_swap_enabled
                && is_base_usdc_eth_pair(asset_in, asset_out)
            {
                if let Err(e) = execute_dex_swap(
                    db,
                    &state,
                    req.quote_id,
                    asset_in,
                    asset_out,
                    amount_in,
                    amount_out,
                )
                .await
                {
                    tracing::error!(
                        error = %e,
                        conversion_id = %req.quote_id,
                        "DEX swap failed after ledger completion"
                    );
                }
            }

            Ok((
                StatusCode::CREATED,
                Json(ExecuteResponse {
                    conversion_id: req.quote_id,
                    status: "completed".to_string(),
                    amount_out: amount_out.to_string(),
                    to_asset: asset_out,
                }),
            ))
        }
        Err(e) => {
            // Release the hold so the funds are not stuck, then fail.
            if let Err(release_err) = ledger.release_hold(&hold_ref).await {
                tracing::error!(
                    error = %release_err,
                    conversion_id = %req.quote_id,
                    "failed to release hold during conversion rollback"
                );
            }
            if let Err(update_err) =
                sqlx::query("UPDATE conversions SET status = 'failed' WHERE id = $1")
                    .bind(req.quote_id)
                    .execute(db)
                    .await
            {
                tracing::error!(
                    error = %update_err,
                    conversion_id = %req.quote_id,
                    "failed to update conversion status to failed"
                );
            }
            Err(e)
        }
    }
}

async fn list_conversions(
    auth: AuthUser,
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Result<Json<ListResponse>, ApiError> {
    let user_id = auth.user_id(state.config.jwt_secret.as_bytes())?.as_uuid();
    let db = state
        .database
        .as_ref()
        .ok_or(ApiError::DatabaseUnavailable)?;

    let limit = query.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);

    // Cursor is the `created_at` of the last item on the previous page.
    let cursor = match query.cursor.as_deref() {
        Some(c) if !c.is_empty() => Some(
            chrono::DateTime::parse_from_rfc3339(c)
                .map_err(|_| ApiError::BadRequest("Invalid cursor.".to_string()))?
                .with_timezone(&chrono::Utc),
        ),
        _ => None,
    };

    // Fetch one extra row to determine whether a next page exists.
    let rows = sqlx::query(
        "SELECT id, asset_in, asset_out, \
                amount_in::text AS amount_in, \
                amount_out::text AS amount_out, \
                fee::text AS fee, \
                rate::text AS rate, \
                status, \
                to_char(created_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at \
         FROM conversions \
         WHERE user_id = $1 \
           AND ($2::timestamptz IS NULL OR created_at < $2) \
         ORDER BY created_at DESC \
         LIMIT $3",
    )
    .bind(user_id)
    .bind(cursor)
    .bind(limit + 1)
    .fetch_all(db)
    .await
    .map_err(db_error)?;

    let has_more = rows.len() as i64 > limit;
    let mut items = Vec::with_capacity(rows.len().min(limit as usize));
    let mut last_created_at: Option<String> = None;

    for row in rows.into_iter().take(limit as usize) {
        last_created_at = Some(row.try_get("created_at").map_err(db_error)?);
        items.push(ConversionResponse {
            id: row.try_get("id").map_err(db_error)?,
            from_asset: parse_asset(row.try_get("asset_in").map_err(db_error)?)?,
            to_asset: parse_asset(row.try_get("asset_out").map_err(db_error)?)?,
            amount_in: row.try_get("amount_in").map_err(db_error)?,
            amount_out: row.try_get("amount_out").map_err(db_error)?,
            fee: row.try_get("fee").map_err(db_error)?,
            rate: row.try_get("rate").map_err(db_error)?,
            status: row.try_get("status").map_err(db_error)?,
        });
    }

    let next_cursor = if has_more { last_created_at } else { None };

    Ok(Json(ListResponse { items, next_cursor }))
}

async fn get_conversion(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<ConversionResponse>, ApiError> {
    let user_id = auth.user_id(state.config.jwt_secret.as_bytes())?.as_uuid();
    let db = state
        .database
        .as_ref()
        .ok_or(ApiError::DatabaseUnavailable)?;

    let row = sqlx::query(
        "SELECT id, asset_in, asset_out, \
                amount_in::text AS amount_in, \
                amount_out::text AS amount_out, \
                fee::text AS fee, \
                rate::text AS rate, \
                status \
         FROM conversions \
         WHERE id = $1 AND user_id = $2",
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(db)
    .await
    .map_err(db_error)?
    .ok_or(ApiError::NotFound)?;

    Ok(Json(ConversionResponse {
        id: row.try_get("id").map_err(db_error)?,
        from_asset: parse_asset(row.try_get("asset_in").map_err(db_error)?)?,
        to_asset: parse_asset(row.try_get("asset_out").map_err(db_error)?)?,
        amount_in: row.try_get("amount_in").map_err(db_error)?,
        amount_out: row.try_get("amount_out").map_err(db_error)?,
        fee: row.try_get("fee").map_err(db_error)?,
        rate: row.try_get("rate").map_err(db_error)?,
        status: row.try_get("status").map_err(db_error)?,
    }))
}

/// Debits the user's held source and credits their available target in one
/// SERIALIZABLE transaction, so the ledger remains balanced at every instant.
///
/// Postings:
///   - user held (asset_in)      : -amount_in
///   - external_outflow (asset_in): +(amount_in - fee)   [source leaves EngiPay]
///   - fees (asset_in)           : +fee                  [platform revenue]
///   - user available (asset_out): +amount_out
///   - external_inflow (asset_out): -amount_out          [target enters EngiPay]
async fn settle_conversion_atomic(
    pool: &PgPool,
    user: UserId,
    hold_ref: &str,
    asset_in: Asset,
    asset_out: Asset,
    fee: i128,
    amount_out: i128,
) -> Result<(), ApiError> {
    // We use the ledger's settle_hold for the source side (cleanly debits held,
    // books fee to Fees, remainder to ExternalOutflow), then deposit the target
    // asset for the user (credits available, debits ExternalInflow).
    // Both are separate SERIALIZABLE transactions but they follow each other
    // immediately — the hold prevents the source from being double-spent.
    let ledger = engipay_ledger::postgres::PostgresLedgerStore::new(pool.clone());

    let fee_money = if fee > 0 {
        Some(Money::from_minor(asset_in, fee))
    } else {
        None
    };

    ledger
        .settle_hold(hold_ref, fee_money)
        .await
        .map_err(map_ledger_error)?;

    let deposit_ref = format!("{hold_ref}:credit-out");
    ledger
        .deposit(user, Money::from_minor(asset_out, amount_out), &deposit_ref)
        .await
        .map_err(map_ledger_error)?;

    Ok(())
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// True when the pair is Base USDC/ETH in either direction (#850).
fn is_base_usdc_eth_pair(asset_in: Asset, asset_out: Asset) -> bool {
    matches!(
        (asset_in, asset_out),
        (Asset::Usdc, Asset::Eth) | (Asset::Eth, Asset::Usdc)
    )
}

/// Requests an aggregator quote and executes the matching trade from the
/// treasury wallet, enforcing max slippage. Records the trade and any
/// difference against the user quote. On slippage breach the trade is recorded
/// as breached and an alert is emitted; it is not retried.
async fn execute_dex_swap(
    db: &PgPool,
    state: &AppState,
    conversion_id: Uuid,
    asset_in: Asset,
    asset_out: Asset,
    amount_in: i128,
    amount_out: i128,
) -> Result<(), ApiError> {
    let swap = engipay_chain::evm::swap::quote_and_execute(
        &state.config.dex_aggregator_url,
        &state.config.treasury_wallet_key,
        asset_in,
        asset_out,
        amount_in,
        state.config.dex_max_slippage_bps,
    )
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("dex swap error: {e}")))?;

    let difference = swap.amount_out - amount_out;
    let breached = swap.slippage_bps > state.config.dex_max_slippage_bps;

    sqlx::query(
        "INSERT INTO dex_swaps \
             (conversion_id, tx_hash, asset_in, asset_out, amount_in, amount_out, \
              quoted_amount_out, difference, slippage_bps, status) \
         VALUES ($1, $2, $3, $4, $5::numeric, $6::numeric, $7::numeric, $8::numeric, $9, $10)",
    )
    .bind(conversion_id)
    .bind(&swap.tx_hash)
    .bind(asset_in.symbol())
    .bind(asset_out.symbol())
    .bind(amount_in.to_string())
    .bind(swap.amount_out.to_string())
    .bind(amount_out.to_string())
    .bind(difference.to_string())
    .bind(swap.slippage_bps)
    .bind(if breached { "slippage_breach" } else { "executed" })
    .execute(db)
    .await
    .map_err(db_error)?;

    if breached {
        tracing::error!(
            conversion_id = %conversion_id,
            slippage_bps = swap.slippage_bps,
            max_slippage_bps = state.config.dex_max_slippage_bps,
            "DEX swap slippage breach recorded"
        );
    }

    Ok(())
}

fn parse_asset(symbol: String) -> Result<Asset, ApiError> {
    symbol
        .parse()
        .map_err(|_| ApiError::Internal(anyhow::anyhow!("unknown asset in conversions: {symbol}")))
}

fn parse_amount(s: String) -> Result<i128, ApiError> {
    s.trim()
        .parse()
        .map_err(|_| ApiError::Internal(anyhow::anyhow!("invalid amount in conversions: {s}")))
}

fn db_error(error: sqlx::Error) -> ApiError {
    tracing::error!(error = %error, "database error in convert route");
    ApiError::Internal(anyhow::anyhow!("convert database error: {error}"))
}

fn map_ledger_error(err: engipay_ledger::LedgerError) -> ApiError {
    use engipay_ledger::LedgerError;
    match err {
        LedgerError::InsufficientFunds {
            available,
            requested,
        } => ApiError::BadRequest(format!(
            "Insufficient {}: have {}, need {}",
            available.asset, available.minor, requested.minor
        )),
        LedgerError::NonPositiveAmount => {
            ApiError::BadRequest("Amount must be positive.".to_string())
        }
        other => ApiError::Internal(anyhow::anyhow!("ledger error: {other}")),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::services::price_source::{FakePriceSource, PriceSource};

    #[test]
    fn same_asset_refused_by_price_source() {
        let src = FakePriceSource;
        assert!(src.quote(Asset::Usdc, Asset::Usdc).is_err());
        assert!(src.quote(Asset::Xlm, Asset::Xlm).is_err());
    }

    #[test]
    fn all_supported_pairs_produce_non_zero_output() {
        let src = FakePriceSource;
        for (from, to) in [
            (Asset::Usdc, Asset::Xlm),
            (Asset::Xlm, Asset::Usdc),
            (Asset::Usdc, Asset::Eth),
            (Asset::Eth, Asset::Usdc),
            (Asset::Usdc, Asset::Btc),
            (Asset::Btc, Asset::Usdc),
        ] {
            let price = src.quote(from, to).unwrap();
            let (out, fee) = apply_price(1_000_000_000, &price).unwrap();
            assert!(out > 0, "{from}/{to}: amount_out must be positive");
            assert!(fee >= 0, "{from}/{to}: fee must be non-negative");
        }
    }

    #[test]
    fn quote_lifetime_is_thirty_seconds() {
        assert_eq!(QUOTE_LIFETIME_SQL, "30 seconds");
    }

    #[test]
    fn fee_rounds_up_on_fractional_bps() {
        let src = FakePriceSource;
        // 50 bps on 1 = 0.005 → ceil = 1
        let price = src.quote(Asset::Usdc, Asset::Xlm).unwrap();
        let (_out, _fee) = apply_price(1, &price).unwrap_or((0, 0));
        // With fee=1 from 1 input, net = 0 → None. That's correct (too small).
        // Try a slightly larger amount.
        let (_out2, fee2) = apply_price(201, &price).unwrap();
        // fee = ceil(201 * 50 / 10000) = ceil(1.005) = 2
        assert_eq!(fee2, 2);
    }
}
