//! Buy quotes and orders for Naira, Cedi and Shilling.
//!
//! A quote prices a buy from a fresh, aggregated fiat rate and is valid for a short time.
//! An order is created from a live quote, once. Orders wait in
//! `awaiting_partner` because no local partner is connected yet: no payment is
//! taken, no payment instructions are issued and the ledger is not touched.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use engipay_core::Asset;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;

use crate::AppState;
use crate::error::ApiError;
use crate::routes::auth::AuthUser;
use crate::services::buy::{self, QUOTE_LIFETIME_SQL, Terms};
use crate::services::price_source::{FiatCurrency, FiatRateObservation};
use crate::services::receipt::{self, Receipt, ReceiptType, SignedReceipt};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/buy/quotes", post(create_quote))
        .route("/buy/orders", post(create_order))
        .route("/buy/orders/{id}", get(get_order))
}

const NOT_CONFIGURED: &str = "Buying is not available yet: pricing has not been set up.";

/// Local currencies a buy can be quoted in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuyCurrency {
    Ngn,
    Ghs,
    Kes,
}

impl BuyCurrency {
    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_uppercase().as_str() {
            "NGN" => Some(Self::Ngn),
            "GHS" => Some(Self::Ghs),
            "KES" => Some(Self::Kes),
            _ => None,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Ngn => "NGN",
            Self::Ghs => "GHS",
            Self::Kes => "KES",
        }
    }

    /// Number of minor units in one whole unit of the currency.
    pub fn minor_units(self) -> i128 {
        match self {
            Self::Ngn | Self::Ghs | Self::Kes => 100,
        }
    }

    pub fn fiat_currency(self) -> FiatCurrency {
        match self {
            Self::Ngn => FiatCurrency::Ngn,
            Self::Ghs => FiatCurrency::Ghs,
            Self::Kes => FiatCurrency::Kes,
        }
    }

    /// Human label used in error messages.
    pub fn label(self) -> &'static str {
        match self {
            Self::Ngn => "Naira",
            Self::Ghs => "Cedi",
            Self::Kes => "Shilling",
        }
    }

    /// Payment methods available in the currency's country.
    pub fn payment_methods(self) -> &'static [&'static str] {
        match self {
            Self::Ngn => &["bank_transfer"],
            Self::Ghs => &["momo", "bank_transfer"],
            Self::Kes => &["momo", "bank_transfer"],
        }
    }
}

// ── Request / response types ──────────────────────────────────────────────────

/// `POST /v1/buy/quotes` body.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuoteRequest {
    /// Local currency the user pays in: "NGN", "GHS" or "KES". Defaults to NGN.
    #[serde(default)]
    pub currency: Option<String>,
    /// Amount the user pays, as typed: "5000" or "5,000.50".
    pub naira_amount: String,
    pub asset: Asset,
}

/// A priced buy. Money fields are integer strings so no precision is lost.
#[derive(Debug, Serialize)]
pub struct QuoteResponse {
    pub id: Uuid,
    pub asset: Asset,
    /// Local currency the quote is priced in.
    pub currency: &'static str,
    /// Amount paid, in the currency's minor units.
    pub naira_kobo: String,
    /// Fee taken from the amount, in the currency's minor units.
    pub fee_kobo: String,
    /// Asset the user receives, as a fixed-point decimal.
    pub receive: String,
    pub receive_decimals: u32,
    /// Legacy field name; this is fiat minor units per USDC multiplied by RATE_SCALE.
    pub kobo_per_unit: String,
    /// Exact USD-to-fiat rate used for the quote.
    pub fiat_rate_numerator: String,
    pub fiat_rate_denominator: String,
    pub fiat_rate: String,
    /// Provider ids and individual observed/fetched timestamps used in the median.
    pub price_sources: Vec<String>,
    pub rate_observations: Vec<FiatRateObservation>,
    pub rate_observed_at_unix: i64,
    pub rate_fetched_at_unix: i64,
    /// Payment methods available in the quote's country.
    pub payment_methods: Vec<&'static str>,
    /// RFC 3339 instant after which the quote can no longer be used.
    pub expires_at: String,
}

/// `POST /v1/buy/orders` body.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderRequest {
    pub quote_id: Uuid,
}

#[derive(Debug, Serialize)]
pub struct OrderResponse {
    pub id: Uuid,
    pub quote_id: Uuid,
    pub status: &'static str,
    pub message: &'static str,
    /// Signed receipt so the order can be verified outside the app.
    pub receipt: SignedReceipt,
}

/// `GET /v1/buy/orders/{id}` response.
#[derive(Debug, Serialize)]
pub struct OrderStatusResponse {
    pub id: Uuid,
    pub quote_id: Uuid,
    pub status: String,
    /// RFC 3339 instant after which the order's quote price no longer holds.
    pub expires_at: String,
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

    let currency = match req.currency.as_deref() {
        None => BuyCurrency::Ngn,
        Some(code) => BuyCurrency::parse(code).ok_or_else(|| {
            ApiError::BadRequest(
                "Unsupported currency. Use NGN, GHS or KES.".to_string(),
            )
        })?,
    };

    if req.asset != Asset::Usdc {
        return Err(ApiError::BadRequest(
            "Only USDC can be bought for now.".to_string(),
        ));
    }

    let Some(fee_bps) = state.config.buy_fee_bps else {
        return Err(ApiError::Unavailable(NOT_CONFIGURED.to_string()));
    };

    let fiat_minor = buy::parse_fiat_to_minor(&req.naira_amount).ok_or_else(|| {
        ApiError::BadRequest(format!(
            "Enter a {} amount such as 5000 or 5000.50.",
            currency.label()
        ))
    })?;

    let fiat_rate = state
        .fiat_rate_source
        .quote(currency.fiat_currency())
        .await
        .map_err(|error| ApiError::Unavailable(format!("Fiat rates are unavailable: {error}")))?;

    // One USDC is treated as one USD for this fiat corridor. Keep all money
    // arithmetic integer-only and retain six decimal places of rate precision.
    let fiat_minor_per_unit = fiat_rate
        .rate_numerator
        .checked_mul(currency.minor_units())
        .and_then(|value| value.checked_mul(buy::RATE_SCALE))
        .and_then(|value| value.checked_div(fiat_rate.rate_denominator))
        .filter(|value| *value > 0)
        .ok_or_else(|| {
            ApiError::Unavailable("Fiat rate cannot be represented safely.".to_string())
        })?;

    let terms = Terms {
        fiat_minor_per_unit,
        fee_bps,
    };
    let priced = buy::price(fiat_minor, terms, Asset::Usdc.decimals()).ok_or_else(|| {
        ApiError::BadRequest("This amount is too small to buy any USDC.".to_string())
    })?;

    let rate_observations = serde_json::to_value(&fiat_rate.observations).map_err(|error| {
        ApiError::Internal(anyhow::anyhow!(
            "could not serialize fiat rate provenance: {error}"
        ))
    })?;
    let row = sqlx::query(
        r#"INSERT INTO buy_quotes
               (user_id, asset, currency, naira_kobo, fee_kobo, receive_minor,
                kobo_per_unit, fee_bps, expires_at, price_sources,
                fiat_rate_numerator, fiat_rate_denominator, rate_observations)
           VALUES ($1, $2, $3, $4::numeric, $5::numeric, $6::numeric,
                   $7::numeric, $8, now() + $9::interval, $10::text[],
                   $11::numeric, $12::numeric, $13::jsonb)
           RETURNING id,
                     to_char(expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS expires_at"#,
    )
    .bind(user_id)
    .bind(Asset::Usdc.symbol())
    .bind(currency.code())
    .bind(priced.fiat_minor.to_string())
    .bind(priced.fee_minor.to_string())
    .bind(priced.receive_minor.to_string())
    .bind(fiat_minor_per_unit.to_string())
    .bind(i32::try_from(fee_bps).map_err(|_| ApiError::Unavailable(NOT_CONFIGURED.to_string()))?)
    .bind(QUOTE_LIFETIME_SQL)
    .bind(&fiat_rate.source_ids)
    .bind(fiat_rate.rate_numerator.to_string())
    .bind(fiat_rate.rate_denominator.to_string())
    .bind(rate_observations)
    .fetch_one(db)
    .await
    .map_err(db_error)?;

    let response = QuoteResponse {
        id: row.try_get("id").map_err(db_error)?,
        asset: Asset::Usdc,
        currency: currency.code(),
        naira_kobo: priced.fiat_minor.to_string(),
        fee_kobo: priced.fee_minor.to_string(),
        receive: buy::format_fixed(priced.receive_minor, Asset::Usdc.decimals()),
        receive_decimals: Asset::Usdc.decimals(),
        kobo_per_unit: fiat_minor_per_unit.to_string(),
        fiat_rate_numerator: fiat_rate.rate_numerator.to_string(),
        fiat_rate_denominator: fiat_rate.rate_denominator.to_string(),
        fiat_rate: buy::format_rate(fiat_rate.rate_numerator, fiat_rate.rate_denominator)
            .unwrap_or_else(|| {
                format!(
                    "{}/{}",
                    fiat_rate.rate_numerator,
                    fiat_rate.rate_denominator
                )
            }),
        price_sources: fiat_rate.source_ids,
        rate_observations: fiat_rate.observations,
        rate_observed_at_unix: fiat_rate.observed_at_unix,
        rate_fetched_at_unix: fiat_rate.fetched_at_unix,
        payment_methods: currency.payment_methods().to_vec(),
        expires_at: row.try_get("expires_at").map_err(db_error)?,
    };
    Ok((StatusCode::CREATED, Json(response)))
}

async fn create_order(
    auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<OrderRequest>,
) -> Result<(StatusCode, Json<OrderResponse>), ApiError> {
    let user_id = auth.user_id(state.config.jwt_secret.as_bytes())?.as_uuid();
    let db = state
        .database
        .as_ref()
        .ok_or(ApiError::DatabaseUnavailable)?;

    crate::services::frozen::ensure_not_frozen(db, user_id).await?;

    // One transaction: lock the quote, check it is live and unused, then record
    // the order. Returning early drops the transaction and rolls it back.
    let mut tx = db.begin().await.map_err(db_error)?;

    let quote = sqlx::query(
        r#"SELECT expires_at > now() AS live,
                  naira_kobo::text AS naira_kobo,
                  receive_minor::text AS receive_minor,
                  asset
           FROM buy_quotes WHERE id = $1 AND user_id = $2 FOR UPDATE"#,
    )
    .bind(req.quote_id)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_error)?
    .ok_or(ApiError::NotFound)?;

    let live: bool = quote.try_get("live").map_err(db_error)?;
    if !live {
        return Err(ApiError::Conflict(
            "This quote has expired. Get a new quote.".to_string(),
        ));
    }

    let naira_kobo: String = quote.try_get("naira_kobo").map_err(db_error)?;
    let receive_minor: String = quote.try_get("receive_minor").map_err(db_error)?;
    let asset_symbol: String = quote.try_get("asset").map_err(db_error)?;
    let asset = Asset::from_symbol(&asset_symbol).ok_or_else(|| {
        ApiError::Internal(anyhow::anyhow!(
            "unknown asset on buy quote: {asset_symbol}"
        ))
    })?;

    let inserted = sqlx::query(
        "INSERT INTO buy_orders (quote_id, user_id) VALUES ($1, $2) \
         ON CONFLICT (quote_id) DO NOTHING RETURNING id",
    )
    .bind(req.quote_id)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_error)?;

    let Some(row) = inserted else {
        return Err(ApiError::Conflict(
            "This quote has already been used for an order.".to_string(),
        ));
    };
    let id: Uuid = row.try_get("id").map_err(db_error)?;
    tx.commit().await.map_err(db_error)?;

    let receipt = Receipt {
        receipt_type: ReceiptType::Order,
        reference: id.to_string(),
        quote_id: Some(req.quote_id.to_string()),
        naira_kobo: Some(naira_kobo),
        amount: Some(receive_minor),
        asset: Some(asset.symbol().to_string()),
        issued_at: receipt::now_rfc3339(),
    };
    let receipt = state.receipt_signer.sign(receipt);

    Ok((
        StatusCode::CREATED,
        Json(OrderResponse {
            id,
            quote_id: req.quote_id,
            status: "awaiting_partner",
            message: "Your order is saved. Payment instructions will appear here once a local partner is connected. No money has been taken.",
            receipt,
        }),
    ))
}

/// Returns one of the caller's orders. Anyone else's order is not found, so
/// order existence is never revealed to another user.
async fn get_order(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<OrderStatusResponse>, ApiError> {
    let user_id = auth.user_id(state.config.jwt_secret.as_bytes())?.as_uuid();
    let db = state
        .database
        .as_ref()
        .ok_or(ApiError::DatabaseUnavailable)?;

    let row = sqlx::query(
        r#"SELECT o.id AS id,
                  o.quote_id AS quote_id,
                  o.status AS status,
                  to_char(q.expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS expires_at
           FROM buy_orders o
           JOIN buy_quotes q ON q.id = o.quote_id
           WHERE o.id = $1 AND o.user_id = $2"#,
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(db)
    .await
    .map_err(db_error)?
    .ok_or(ApiError::NotFound)?;

    Ok(Json(OrderStatusResponse {
        id: row.try_get("id").map_err(db_error)?,
        quote_id: row.try_get("quote_id").map_err(db_error)?,
        status: row.try_get("status").map_err(db_error)?,
        expires_at: row.try_get("expires_at").map_err(db_error)?,
    }))
}

fn db_error(error: sqlx::Error) -> ApiError {
    ApiError::Internal(anyhow::anyhow!("buy database error: {error}"))
}

// ── HTTP tests (#644) ─────────────────────────────────────────────────────────
//
// Drive the real router in memory. The 401 tests need no database. The rest
// need DATABASE_URL pointing at a database with every migration applied, so
// they are ignored by default; run them with:
//   DATABASE_URL=postgres://... cargo test -p engipay-api --lib routes::buy -- --include-ignored

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use uuid::Uuid;

    use crate::config::Config;
    use crate::middleware::rate_limit::RateLimiter;
    use crate::{AppState, router};

    /// ₦1,500 per USDC, 1% fee.
    const FEE_BPS: u32 = 100;

    fn config() -> Config {
        let mut config = Config::for_tests();
        config.buy_fee_bps = Some(FEE_BPS);
        config
    }

    fn app(pool: Option<sqlx::PgPool>) -> axum::Router {
        let config = config();
        router(
            AppState::with_fakes(pool, config.clone(), RateLimiter::new()),
            &config,
        )
    }

    async fn db_app() -> (axum::Router, sqlx::PgPool) {
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
        (app(Some(pool.clone())), pool)
    }

    async fn user(pool: &sqlx::PgPool) -> String {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id) VALUES ($1)")
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
        crate::auth::jwt::create_token(id, String::new(), config().jwt_secret.as_bytes()).unwrap()
    }

    async fn post(
        app: &axum::Router,
        path: &str,
        token: Option<&str>,
        body: Value,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder()
            .method("POST")
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let response = app
            .clone()
            .oneshot(builder.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    // ── 401 ───────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn a_quote_without_a_token_is_401() {
        let (status, body) = post(
            &app(None),
            "/v1/buy/quotes",
            None,
            json!({ "naira_amount": "5000", "asset": "USDC" }),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
        assert_eq!(body["error"]["code"], "unauthorized");
    }

    #[tokio::test]
    async fn a_quote_with_a_bad_token_is_401() {
        let (status, body) = post(
            &app(None),
            "/v1/buy/quotes",
            Some("not-a-jwt"),
            json!({ "naira_amount": "5000", "asset": "USDC" }),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
        assert_eq!(body["error"]["code"], "unauthorized");
    }

    #[tokio::test]
    async fn an_order_without_a_token_is_401() {
        let (status, body) = post(
            &app(None),
            "/v1/buy/orders",
            None,
            json!({ "quote_id": Uuid::new_v4() }),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
        assert_eq!(body["error"]["code"], "unauthorized");
    }

    #[tokio::test]
    async fn an_order_with_a_bad_token_is_401() {
        let (status, body) = post(
            &app(None),
            "/v1/buy/orders",
            Some("not-a-jwt"),
            json!({ "quote_id": Uuid::new_v4() }),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
        assert_eq!(body["error"]["code"], "unauthorized");
    }

    // ── Invalid amount ────────────────────────────────────────────────────────

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn an_invalid_naira_amount_is_400() {
        let (app, pool) = db_app().await;
        let token = user(&pool).await;

        for amount in ["", "abc", "-5000", "5000.505", "0"] {
            let (status, body) = post(
                &app,
                "/v1/buy/quotes",
                Some(&token),
                json!({ "naira_amount": amount, "asset": "USDC" }),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "amount {amount:?}: {body}");
            assert_eq!(body["error"]["code"], "bad_request", "amount {amount:?}");
        }
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn an_amount_too_small_to_buy_anything_is_400() {
        let (app, pool) = db_app().await;
        let token = user(&pool).await;

        // One kobo cannot buy a single smallest unit of USDC after the fee.
        let (status, body) = post(
            &app,
            "/v1/buy/quotes",
            Some(&token),
            json!({ "naira_amount": "0.01", "asset": "USDC" }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }

    // ── Quote then order ──────────────────────────────────────────────────────

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_quote_then_an_order_succeeds() {
        let (app, pool) = db_app().await;
        let token = user(&pool).await;

        let (status, quote) = post(
            &app,
            "/v1/buy/quotes",
            Some(&token),
            json!({ "naira_amount": "5,000", "asset": "USDC" }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{quote}");
        assert_eq!(quote["asset"], "USDC");
        assert_eq!(quote["naira_kobo"], "500000");
        assert_eq!(quote["fee_kobo"], "5000");
        assert_eq!(quote["receive"], "3.3000000");
        assert_eq!(quote["fiat_rate"], "1500.000000");
        assert_eq!(quote["fiat_rate_numerator"], "1500");
        assert_eq!(quote["fiat_rate_denominator"], "1");
        assert_eq!(quote["price_sources"].as_array().unwrap().len(), 2);
        assert_eq!(quote["rate_observations"].as_array().unwrap().len(), 2);
        assert!(quote["rate_observations"][0]["fetched_at_unix"].as_i64().is_some());
        assert!(quote["rate_observations"][1]["fetched_at_unix"].as_i64().is_some());
        assert_eq!(quote["kobo_per_unit"], (150_000i128 * buy::RATE_SCALE).to_string());
        assert!(quote["expires_at"].as_str().is_some_and(|s| !s.is_empty()));
        let quote_id = quote["id"].as_str().unwrap().to_owned();

        let (status, order) = post(
            &app,
            "/v1/buy/orders",
            Some(&token),
            json!({ "quote_id": quote_id }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{order}");
        assert_eq!(order["quote_id"], quote_id);
        assert_eq!(order["status"], "awaiting_partner");
        assert!(order["id"].as_str().is_some());
        assert!(order["receipt"].is_object(), "{order}");
    }

    // ── GHS and KES quotes ────────────────────────────────────────────────────

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_ghs_quote_then_an_order_succeeds() {
        let (app, pool) = db_app().await;
        let token = user(&pool).await;

        let (status, quote) = post(
            &app,
            "/v1/buy/quotes",
            Some(&token),
            json!({ "currency": "GHS", "naira_amount": "500", "asset": "USDC" }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{quote}");
        assert_eq!(quote["currency"], "GHS");
        assert_eq!(quote["asset"], "USDC");
        assert_eq!(quote["naira_kobo"], "50000");
        assert_eq!(quote["fee_kobo"], "500");
        assert_eq!(quote["receive"], "41.2500000");
        assert_eq!(quote["kobo_per_unit"], (1_200i128 * buy::RATE_SCALE).to_string());
        let methods = quote["payment_methods"].as_array().unwrap();
        assert!(methods.iter().any(|m| m == "momo"), "{quote}");
        let quote_id = quote["id"].as_str().unwrap().to_owned();

        let (status, order) = post(
            &app,
            "/v1/buy/orders",
            Some(&token),
            json!({ "quote_id": quote_id }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{order}");
        assert_eq!(order["quote_id"], quote_id);
        assert_eq!(order["status"], "awaiting_partner");
        assert!(order["receipt"].is_object(), "{order}");
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_kes_quote_then_an_order_succeeds() {
        let (app, pool) = db_app().await;
        let token = user(&pool).await;

        let (status, quote) = post(
            &app,
            "/v1/buy/quotes",
            Some(&token),
            json!({ "currency": "KES", "naira_amount": "1,500", "asset": "USDC" }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{quote}");
        assert_eq!(quote["currency"], "KES");
        assert_eq!(quote["asset"], "USDC");
        assert_eq!(quote["naira_kobo"], "150000");
        assert_eq!(quote["fee_kobo"], "1500");
        assert_eq!(quote["receive"], "11.4230769");
        assert_eq!(quote["kobo_per_unit"], (13_000i128 * buy::RATE_SCALE).to_string());
        let methods = quote["payment_methods"].as_array().unwrap();
        assert!(methods.iter().any(|m| m == "momo"), "{quote}");
        let quote_id = quote["id"].as_str().unwrap().to_owned();

        let (status, order) = post(
            &app,
            "/v1/buy/orders",
            Some(&token),
            json!({ "quote_id": quote_id }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{order}");
        assert_eq!(order["quote_id"], quote_id);
        assert_eq!(order["status"], "awaiting_partner");
        assert!(order["receipt"].is_object(), "{order}");
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn an_unsupported_currency_is_400() {
        let (app, pool) = db_app().await;
        let token = user(&pool).await;

        let (status, body) = post(
            &app,
            "/v1/buy/quotes",
            Some(&token),
            json!({ "currency": "USD", "naira_amount": "5000", "asset": "USDC" }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], "bad_request");
    }
}
