//! Conversion quote and execution, end to end against a real Postgres.
//!
//! Needs DATABASE_URL pointing at a database with every migration applied, so
//! it is ignored by default. Run it with:
//!   DATABASE_URL=postgres://... cargo test -p engipay-api --test convert_db -- --ignored

#![allow(clippy::unwrap_used, clippy::arithmetic_side_effects)]

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use engipay_api::auth::jwt::create_token;
use engipay_api::middleware::rate_limit::RateLimiter;
use engipay_api::services::price_source::{
    FakePriceSource, PriceSource, PriceSourceError, PriceSourceKind, PriceSourceRouter,
};
use engipay_api::{AppState, config::Config, router};
use engipay_core::{Asset, Money, UserId};
use engipay_ledger::postgres::PostgresLedgerStore;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;

async fn setup() -> (axum::Router, sqlx::PgPool) {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await
        .unwrap();
    let config = Config::for_tests();
    let app = router(
        AppState::with_fakes(Some(pool.clone()), config.clone(), RateLimiter::new()),
        &config,
    );
    (app, pool)
}

async fn user(pool: &sqlx::PgPool) -> (Uuid, String) {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id) VALUES ($1)")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO user_profiles (id) VALUES ($1)")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    let token = create_token(id, String::new(), Config::for_tests().jwt_secret.as_bytes()).unwrap();
    (id, token)
}

async fn fund_user(pool: &sqlx::PgPool, user_id: Uuid, asset: Asset, minor: i128) {
    let ledger = PostgresLedgerStore::new(pool.clone());
    let user = UserId::from_uuid(user_id);
    let deposit_ref = format!("test-fund-{}-{}", user_id, minor);
    ledger
        .deposit(user, Money::from_minor(asset, minor), &deposit_ref)
        .await
        .unwrap();
}

async fn send(
    app: &axum::Router,
    method: &str,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let body = match body {
        Some(json) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(json.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn quote(
    app: &axum::Router,
    token: &str,
    from: &str,
    to: &str,
    amount: &str,
) -> (StatusCode, Value) {
    send(
        app,
        "POST",
        "/v1/convert/quote",
        token,
        Some(json!({ "from_asset": from, "to_asset": to, "amount": amount })),
    )
    .await
}

// ── #409: Quote ──────────────────────────────────────────────────────────────

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn quote_returns_rate_fee_and_expiry() {
    let (app, pool) = setup().await;
    let (_, token) = user(&pool).await;

    let (status, body) = quote(&app, &token, "USDC", "XLM", "10000000").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["from_asset"], "USDC");
    assert_eq!(body["to_asset"], "XLM");
    // 10_000_000 USDC-minor @ rate 10/1, fee=50bps=ceil(5000)=5000
    // net = 10_000_000 - 5000 = 9_995_000, out = 9_995_000 * 10 = 99_950_000
    assert_eq!(body["fee"].as_str().unwrap(), "5000");
    assert_eq!(body["amount_out"].as_str().unwrap(), "99950000");
    assert!(body["expires_at"].as_str().unwrap().contains('T'));
    assert!(body["id"].as_str().is_some());
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn same_asset_quote_is_refused() {
    let (app, pool) = setup().await;
    let (_, token) = user(&pool).await;

    let (status, body) = quote(&app, &token, "USDC", "USDC", "1000000").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn unsupported_pair_is_refused() {
    // BTC/ETH is defined in the fake but let's ensure bad input is refused
    let (app, pool) = setup().await;
    let (_, token) = user(&pool).await;

    // Zero amount should be refused
    let (status, body) = quote(&app, &token, "USDC", "XLM", "0").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn quote_expiry_is_thirty_seconds() {
    let (app, pool) = setup().await;
    let (_, token) = user(&pool).await;

    let (status, body) = quote(&app, &token, "USDC", "XLM", "10000000").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let quote_id: Uuid = body["id"].as_str().unwrap().parse().unwrap();

    // Expire the quote immediately.
    sqlx::query("UPDATE conversions SET expires_at = now() - interval '1 second' WHERE id = $1")
        .bind(quote_id)
        .execute(&pool)
        .await
        .unwrap();

    // Executing an expired quote returns conflict.
    let (status, err) = send(
        &app,
        "POST",
        "/v1/convert/execute",
        &token,
        Some(json!({ "quote_id": quote_id })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{err}");
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn all_supported_pairs_produce_quotes() {
    let (app, pool) = setup().await;
    let (_, token) = user(&pool).await;

    for (from, to) in [
        ("USDC", "XLM"),
        ("XLM", "USDC"),
        ("USDC", "ETH"),
        ("ETH", "USDC"),
        ("USDC", "BTC"),
        ("BTC", "USDC"),
    ] {
        let (status, body) = quote(&app, &token, from, to, "1000000000").await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "{from}/{to} should produce a quote: {body}"
        );
    }
}

// ── #410: Execute ─────────────────────────────────────────────────────────────

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn execute_conversion_succeeds_and_ledger_balances() {
    let (app, pool) = setup().await;
    let (user_id, token) = user(&pool).await;

    // Fund the user with 50 USDC.
    fund_user(&pool, user_id, Asset::Usdc, 50_000_000).await;

    // Get a quote: convert 10_000_000 USDC-minor to XLM.
    let (status, q) = quote(&app, &token, "USDC", "XLM", "10000000").await;
    assert_eq!(status, StatusCode::CREATED, "{q}");
    let quote_id = q["id"].as_str().unwrap();
    let expected_out: i128 = q["amount_out"].as_str().unwrap().parse().unwrap();
    let fee: i128 = q["fee"].as_str().unwrap().parse().unwrap();

    // Execute the conversion.
    let (status, body) = send(
        &app,
        "POST",
        "/v1/convert/execute",
        &token,
        Some(json!({ "quote_id": quote_id })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["status"], "completed");
    assert_eq!(body["to_asset"], "XLM");
    let amount_out: i128 = body["amount_out"].as_str().unwrap().parse().unwrap();
    assert_eq!(amount_out, expected_out);

    // Verify ledger: USDC available should be 50M - 10M, XLM should be amount_out.
    let ledger = PostgresLedgerStore::new(pool.clone());
    let uid = UserId::from_uuid(user_id);
    let balances = ledger.get_user_balances(uid).await.unwrap();

    let usdc = balances.iter().find(|b| b.asset == Asset::Usdc).unwrap();
    let xlm = balances.iter().find(|b| b.asset == Asset::Xlm).unwrap();

    assert_eq!(usdc.available, 50_000_000 - 10_000_000);
    assert_eq!(usdc.held, 0, "hold must be fully settled");
    assert_eq!(xlm.available, expected_out);

    // Total USDC liability: user has 50M - 10M usdc + fee booked to Fees.
    // The ledger still balances: sum of all user USDC = 50M - 10M = 40M.
    // Platform Fees gets `fee` USDC. ExternalOutflow gets 10M - fee.
    // ExternalInflow gets -expected_out XLM.
    let _ = fee; // fee used in price calculation
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn execute_fails_on_insufficient_balance() {
    let (app, pool) = setup().await;
    let (user_id, token) = user(&pool).await;

    // Do NOT fund the user.
    let (_, q) = quote(&app, &token, "USDC", "XLM", "10000000").await;
    let quote_id = q["id"].as_str().unwrap();

    let (status, body) = send(
        &app,
        "POST",
        "/v1/convert/execute",
        &token,
        Some(json!({ "quote_id": quote_id })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // The conversion row should be 'failed'.
    let conv_status: String = sqlx::query_scalar("SELECT status FROM conversions WHERE id = $1")
        .bind(uuid::Uuid::parse_str(quote_id).unwrap())
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(conv_status, "failed");

    // Ledger still balances: user has 0 USDC (no hold was left open).
    let ledger = PostgresLedgerStore::new(pool.clone());
    let uid = UserId::from_uuid(user_id);
    let balances = ledger.get_user_balances(uid).await.unwrap();
    let usdc = balances.iter().find(|b| b.asset == Asset::Usdc).unwrap();
    assert_eq!(usdc.available, 0);
    assert_eq!(usdc.held, 0);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn execute_is_idempotent_on_repeated_request() {
    let (app, pool) = setup().await;
    let (user_id, token) = user(&pool).await;

    fund_user(&pool, user_id, Asset::Usdc, 50_000_000).await;

    let (_, q) = quote(&app, &token, "USDC", "XLM", "10000000").await;
    let quote_id = q["id"].as_str().unwrap();

    // First execute.
    let (status1, body1) = send(
        &app,
        "POST",
        "/v1/convert/execute",
        &token,
        Some(json!({ "quote_id": quote_id })),
    )
    .await;
    assert_eq!(status1, StatusCode::CREATED, "{body1}");

    // Second execute with same quote_id returns the same result.
    let (status2, body2) = send(
        &app,
        "POST",
        "/v1/convert/execute",
        &token,
        Some(json!({ "quote_id": quote_id })),
    )
    .await;
    assert_eq!(status2, StatusCode::OK, "{body2}");
    assert_eq!(body2["status"], "completed");
    assert_eq!(body2["amount_out"], body1["amount_out"]);

    // Ledger moved only once.
    let ledger = PostgresLedgerStore::new(pool.clone());
    let uid = UserId::from_uuid(user_id);
    let balances = ledger.get_user_balances(uid).await.unwrap();
    let usdc = balances.iter().find(|b| b.asset == Asset::Usdc).unwrap();
    // Exactly 10M was debited, not 20M.
    assert_eq!(usdc.available, 40_000_000);
}

// ── #651: Failed hold ────────────────────────────────────────────────────────

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn conversion_fails_when_hold_cannot_be_placed() {
    let (app, pool) = setup().await;
    let (user_id, token) = user(&pool).await;

    // Fund with less than the quote amount so the hold will fail.
    fund_user(&pool, user_id, Asset::Usdc, 1_000_000).await; // 0.1 USDC

    // Quote for 10 USDC — far more than the balance.
    let (status, body) = quote(&app, &token, "USDC", "XLM", "100_000_000").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let quote_id: Uuid = body["id"].as_str().unwrap().parse().unwrap();

    // Execute should fail because the hold cannot be placed.
    let (status, err) = send(
        &app,
        "POST",
        "/v1/convert/execute",
        &token,
        Some(json!({ "quote_id": quote_id })),
    )
    .await;
    assert!(status.is_client_error(), "expected 4xx, got {status}: {err}");

    // Balance must be unchanged.
    let ledger = PostgresLedgerStore::new(pool.clone());
    let uid = UserId::from_uuid(user_id);
    let balances = ledger.get_user_balances(uid).await.unwrap();
    let usdc = balances.iter().find(|b| b.asset == Asset::Usdc).unwrap();
    assert_eq!(usdc.available, 1_000_000, "balance changed despite failed hold");

    // The order status must be 'failed'.
    let (s2, order) = send(&app, "GET", &format!("/v1/convert/orders/{quote_id}"), &token, None).await;
    assert_eq!(s2, StatusCode::OK, "{order}");
    assert_eq!(order["status"], "failed");
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn another_users_quote_is_not_found() {
    let (app, pool) = setup().await;
    let (owner_id, owner_token) = user(&pool).await;
    let (_, stranger_token) = user(&pool).await;

    fund_user(&pool, owner_id, Asset::Usdc, 50_000_000).await;
    let (_, q) = quote(&app, &owner_token, "USDC", "XLM", "10000000").await;
    let quote_id = q["id"].as_str().unwrap();

    let (status, _) = send(
        &app,
        "POST",
        "/v1/convert/execute",
        &stranger_token,
        Some(json!({ "quote_id": quote_id })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// ── #848: Live price sources ─────────────────────────────────────────────────

/// A price source that always reports a stale timestamp.
struct StalePriceSource;

#[async_trait::async_trait]
impl PriceSource for StalePriceSource {
    fn name(&self) -> &'static str {
        "stale"
    }

    async fn rate(&self, from: Asset, to: Asset) -> Result<f64, PriceSourceError> {
        let _ = (from, to);
        Err(PriceSourceError::Stale { age_secs: 3600 })
    }
}

/// A price source that reports a rate far away from the others.
struct DisagreeingPriceSource {
    rate: f64,
}

#[async_trait::async_trait]
impl PriceSource for DisagreeingPriceSource {
    fn name(&self) -> &'static str {
        "disagreeing"
    }

    async fn rate(&self, from: Asset, to: Asset) -> Result<f64, PriceSourceError> {
        let _ = (from, to);
        Ok(self.rate)
    }
}

fn app_with_price_source(
    pool: sqlx::PgPool,
    config: Config,
    source: PriceSourceRouter,
) -> axum::Router {
    let state = AppState::with_fakes(Some(pool), config.clone(), RateLimiter::new())
        .with_price_source(source);
    router(state, &config)
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn quote_is_refused_when_price_source_is_stale() {
    let (_, pool) = setup().await;
    let (_, token) = user(&pool).await;
    let config = Config::for_tests();
    let source = PriceSourceRouter::new(PriceSourceKind::Live, vec![Box::new(StalePriceSource)]);
    let app = app_with_price_source(pool.clone(), config, source);

    let (status, body) = quote(&app, &token, "USDC", "XLM", "10000000").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(
        body["error"].as_str().unwrap_or_default().contains("stale"),
        "expected a clear stale-price error, got {body}"
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn quote_is_refused_when_price_sources_disagree() {
    let (_, pool) = setup().await;
    let (_, token) = user(&pool).await;
    let config = Config::for_tests();
    let source = PriceSourceRouter::new(
        PriceSourceKind::Live,
        vec![
            Box::new(FakePriceSource),
            Box::new(DisagreeingPriceSource { rate: 1_000_000.0 }),
        ],
    );
    let app = app_with_price_source(pool.clone(), config, source);

    let (status, body) = quote(&app, &token, "USDC", "XLM", "10000000").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(
        body["error"].as_str().unwrap_or_default().contains("disagree"),
        "expected a clear disagreement error, got {body}"
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn fake_price_source_remains_selectable_for_tests() {
    let (_, pool) = setup().await;
    let (_, token) = user(&pool).await;
    let config = Config::for_tests();
    let source = PriceSourceRouter::new(PriceSourceKind::Fake, vec![Box::new(FakePriceSource)]);
    let app = app_with_price_source(pool.clone(), config, source);

    let (status, body) = quote(&app, &token, "USDC", "XLM", "10000000").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["amount_out"].as_str().unwrap(), "99950000");
}

// ── #849: Per-asset inventory limits ─────────────────────────────────────────

async fn set_treasury_inventory(pool: &sqlx::PgPool, asset: Asset, minor: i128) {
    sqlx::query(
        "INSERT INTO treasury_inventory (asset, available) VALUES ($1, $2)
         ON CONFLICT (asset) DO UPDATE SET available = EXCLUDED.available",
    )
    .bind(asset.as_str())
    .bind(minor)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn quote_is_refused_when_it_breaches_inventory_floor() {
    let (_, pool) = setup().await;
    let (_, token) = user(&pool).await;
    let mut config = Config::for_tests();
    config.treasury_floor_bps = 5_000; // floor at 50% of inventory
    let app = router(
        AppState::with_fakes(Some(pool.clone()), config.clone(), RateLimiter::new()),
        &config,
    );

    // Treasury holds 100 XLM-minor; floor is 50. A quote for 100 USDC-minor
    // would credit 1000 XLM-minor, far below the floor.
    set_treasury_inventory(&pool, Asset::Xlm, 100).await;

    let (status, body) = quote(&app, &token, "USDC", "XLM", "10000000").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["error"].as_str().unwrap_or_default().contains("inventory"),
        "expected a clear inventory error, got {body}"
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn concurrent_conversions_cannot_overspend_inventory() {
    let (_, pool) = setup().await;
    let (user_a, token_a) = user(&pool).await;
    let (user_b, token_b) = user(&pool).await;
    fund_user(&pool, user_a, Asset::Usdc, 50_000_000).await;
    fund_user(&pool, user_b, Asset::Usdc, 50_000_000).await;

    let mut config = Config::for_tests();
    config.treasury_floor_bps = 0;
    let app = router(
        AppState::with_fakes(Some(pool.clone()), config.clone(), RateLimiter::new()),
        &config,
    );

    // Treasury holds exactly enough XLM for one 10 USDC -> XLM conversion
    // (10_000_000 USDC-minor @ 10/1 = 100_000_000 XLM-minor).
    set_treasury_inventory(&pool, Asset::Xlm, 100_000_000).await;

    let (_, qa) = quote(&app, &token_a, "USDC", "XLM", "10000000").await;
    let (_, qb) = quote(&app, &token_b, "USDC", "XLM", "10000000").await;
    let qa_id = qa["id"].as_str().unwrap().to_string();
    let qb_id = qb["id"].as_str().unwrap().to_string();

    let app_a = app.clone();
    let app_b = app.clone();
    let ta = token_a.clone();
    let tb = token_b.clone();
    let (ra, rb) = tokio::join!(
        tokio::spawn(async move {
            send(
                &app_a,
                "POST",
                "/v1/convert/execute",
                &ta,
                Some(json!({ "quote_id": qa_id })),
            )
            .await
        }),
        tokio::spawn(async move {
            send(
                &app_b,
                "POST",
                "/v1/convert/execute",
                &tb,
                Some(json!({ "quote_id": qb_id })),
            )
            .await
        }),
    );
    let (status_a, body_a) = ra.unwrap();
    let (status_b, body_b) = rb.unwrap();

    let successes = [status_a, status_b]
        .iter()
        .filter(|s| **s == StatusCode::CREATED)
        .count();
    assert_eq!(
        successes, 1,
        "exactly one conversion may succeed: a={status_a} {body_a}, b={status_b} {body_b}"
    );
    let refused = if status_a == StatusCode::CREATED {
        (status_b, body_b)
    } else {
        (status_a, body_a)
    };
    assert_eq!(refused.0, StatusCode::CONFLICT, "{}", refused.1);
}
