//! SEP-24 Naira withdrawal flows, end to end against a real Postgres (#829).
//!
//! Covers the two outcomes the issue calls out: a withdrawal that completes
//! (hold settled, ledger balanced) and one the anchor fails (hold released).
//! Needs DATABASE_URL.  Run with:
//!   DATABASE_URL=postgres://... cargo test -p engipay-api --test naira_db -- --ignored

#![allow(clippy::unwrap_used, clippy::arithmetic_side_effects)]

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use engipay_api::auth::jwt::create_token;
use engipay_api::middleware::rate_limit::RateLimiter;
use engipay_api::{AppState, config::Config, router};
use engipay_core::{Asset, Money, UserId};
use engipay_ledger::postgres::PostgresLedgerStore;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;

const FUNDED_USDC_MINOR: i128 = 100_000_000;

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

async fn fund_user(pool: &sqlx::PgPool, user_id: Uuid) {
    let ledger = PostgresLedgerStore::new(pool.clone());
    let uid = UserId::from_uuid(user_id);
    ledger
        .deposit(
            uid,
            Money::from_minor(Asset::Usdc, FUNDED_USDC_MINOR),
            &format!("naira-test-fund-{}", user_id),
        )
        .await
        .unwrap();
}

async fn balances(pool: &sqlx::PgPool, user_id: Uuid) -> (i128, i128) {
    let ledger = PostgresLedgerStore::new(pool.clone());
    let balances = ledger
        .get_user_balances(UserId::from_uuid(user_id))
        .await
        .unwrap();
    let usdc = balances.iter().find(|b| b.asset == Asset::Usdc).unwrap();
    (usdc.available, usdc.held)
}

async fn anchor_account() -> String {
    format!("G{}", "A".repeat(55))
}

async fn post_json(
    app: &axum::Router,
    path: &str,
    token: &str,
    body: Value,
) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

/// Starts a Naira withdrawal and returns its anchor transaction id.
async fn start_withdrawal(app: &axum::Router, token: &str, amount: &str) -> (StatusCode, Value) {
    post_json(
        app,
        "/v1/naira/withdrawals",
        token,
        json!({
            "amount": amount,
            "bank_account": "0123456789",
            "bank_code": "044",
            "account_name": "John Doe"
        }),
    )
    .await
}

/// Reports `pending_user_transfer_start` for the anchor transaction, the SEP-24
/// status at which the anchor expects its USDC.
async fn report_transfer_start(
    app: &axum::Router,
    token: &str,
    transaction_id: Uuid,
) -> (StatusCode, Value) {
    post_json(
        app,
        &format!("/v1/naira/transactions/{transaction_id}/complete"),
        token,
        json!({
            "anchor_status": "pending_user_transfer_start",
            "withdraw_anchor_account": anchor_account().await,
            "withdraw_memo": "naira-pay-9412",
            "withdraw_memo_type": "text"
        }),
    )
    .await
}

async fn withdrawal_row(
    pool: &sqlx::PgPool,
    transaction_id: Uuid,
) -> Option<(String, String, Option<String>, String, String, String)> {
    sqlx::query_as(
        "SELECT w.status::text, w.destination, w.memo, w.asset, w.chain, w.hold_reference \
         FROM anchor_transactions at \
         JOIN withdrawals w ON w.id = at.withdrawal_id \
         WHERE at.transaction_id = $1",
    )
    .bind(transaction_id)
    .fetch_optional(pool)
    .await
    .unwrap()
}

// The test-anchor withdrawal completes end to end and the ledger balances.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_anchor_withdrawal_completes_end_to_end() {
    let (app, pool) = setup().await;
    let (user_id, token) = user(&pool).await;
    fund_user(&pool, user_id).await;

    // Start: the USDC is held, nothing has left the user's total.
    let (status, body) = start_withdrawal(&app, &token, "2.00").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let transaction_id: Uuid = body["transaction_id"].as_str().unwrap().parse().unwrap();
    let (available, held) = balances(&pool, user_id).await;
    assert_eq!(available, FUNDED_USDC_MINOR - 2_000_000);
    assert_eq!(held, 2_000_000);

    // pending_user_transfer_start: the held amount becomes a normal
    // pending_broadcast Stellar withdrawal addressed to the anchor with its memo.
    let account = anchor_account().await;
    let (status, body) = report_transfer_start(&app, &token, transaction_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "pending_user_transfer_start");
    assert_eq!(body["withdrawal_status"], "pending_broadcast");

    let row = withdrawal_row(&pool, transaction_id).await.unwrap();
    assert_eq!(row.0, "pending_broadcast");
    assert_eq!(row.1, account);
    assert_eq!(row.2.as_deref(), Some("naira-pay-9412"));
    assert_eq!(row.3, "USDC");
    assert_eq!(row.4, "stellar");
    assert_eq!(row.5, format!("naira-withdrawal:{transaction_id}"));

    let amount: i128 =
        sqlx::query_scalar("SELECT amount::text FROM withdrawals WHERE hold_reference = $1")
            .bind(&row.5)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(amount, 2_000_000);

    // Simulate the broadcast pipeline confirming the on-chain payment.
    sqlx::query("UPDATE withdrawals SET status = 'confirmed', tx_hash = 'hash-abc' WHERE hold_reference = $1")
        .bind(&row.5)
        .execute(&pool)
        .await
        .unwrap();

    // Anchor completion: the hold settles and both rows close.
    let (status, body) = post_json(
        &app,
        &format!("/v1/naira/transactions/{transaction_id}/complete"),
        &token,
        json!({"anchor_status": "completed", "stellar_tx_hash": "hash-abc"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "completed");
    assert_eq!(body["withdrawal_status"], "completed");
    assert_eq!(body["stellar_tx_hash"], "hash-abc");

    let row = withdrawal_row(&pool, transaction_id).await.unwrap();
    assert_eq!(row.0, "completed");

    // The ledger balances: the held bucket is empty and the principal has left
    // the user's available balance exactly once.
    let (available, held) = balances(&pool, user_id).await;
    assert_eq!(available, FUNDED_USDC_MINOR - 2_000_000);
    assert_eq!(held, 0);
    let hold_state: String =
        sqlx::query_scalar("SELECT state FROM ledger_holds WHERE reference = $1")
            .bind(row.5)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(hold_state, "settled");
    let outflow: i128 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::text FROM ledger_postings \
         WHERE owner_kind = 'system' AND system_account = 'external_outflow' \
           AND asset = 'USDC'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        outflow >= 2_000_000,
        "external outflow postings missing: {outflow}"
    );

    // Replaying the completion changes nothing.
    let (status, body) = post_json(
        &app,
        &format!("/v1/naira/transactions/{transaction_id}/complete"),
        &token,
        json!({"anchor_status": "completed", "stellar_tx_hash": "hash-abc"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (available, held) = balances(&pool, user_id).await;
    assert_eq!(available, FUNDED_USDC_MINOR - 2_000_000);
    assert_eq!(held, 0);
}

// An anchor error refunds the user: the hold is released and the queued USDC
// payment is failed so nothing is broadcast for it.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_anchor_withdrawal_error_releases_the_hold() {
    let (app, pool) = setup().await;
    let (user_id, token) = user(&pool).await;
    fund_user(&pool, user_id).await;

    let (status, body) = start_withdrawal(&app, &token, "3.00").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let transaction_id: Uuid = body["transaction_id"].as_str().unwrap().parse().unwrap();
    let hold_reference = format!("naira-withdrawal:{transaction_id}");

    // Failing before the anchor asked for the USDC still refunds the hold.
    let (status, body) = post_json(
        &app,
        &format!("/v1/naira/transactions/{transaction_id}/complete"),
        &token,
        json!({"anchor_status": "error"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "error");
    let (available, held) = balances(&pool, user_id).await;
    assert_eq!(available, FUNDED_USDC_MINOR);
    assert_eq!(held, 0);
    let hold_state: String =
        sqlx::query_scalar("SELECT state FROM ledger_holds WHERE reference = $1")
            .bind(&hold_reference)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(hold_state, "released");
    assert!(withdrawal_row(&pool, transaction_id).await.is_none());

    // Failing after pending_user_transfer_start also fails the queued payment.
    let (user_id, token) = user(&pool).await;
    fund_user(&pool, user_id).await;
    let (status, body) = start_withdrawal(&app, &token, "1.00").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let transaction_id: Uuid = body["transaction_id"].as_str().unwrap().parse().unwrap();
    let (status, body) = report_transfer_start(&app, &token, transaction_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = post_json(
        &app,
        &format!("/v1/naira/transactions/{transaction_id}/complete"),
        &token,
        json!({"anchor_status": "error"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "error");

    let row = withdrawal_row(&pool, transaction_id).await.unwrap();
    assert_eq!(row.0, "failed");
    let (available, held) = balances(&pool, user_id).await;
    assert_eq!(available, FUNDED_USDC_MINOR);
    assert_eq!(held, 0);
    let hold_state: String =
        sqlx::query_scalar("SELECT state FROM ledger_holds WHERE reference = $1")
            .bind(row.5)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(hold_state, "released");
}

// A withdrawal larger than the funded balance is refused before any anchor
// transaction is recorded.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_anchor_withdrawal_without_funds_is_refused() {
    let (app, pool) = setup().await;
    let (user_id, token) = user(&pool).await;
    fund_user(&pool, user_id).await;

    let (status, _) = start_withdrawal(&app, &token, "500.00").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (available, held) = balances(&pool, user_id).await;
    assert_eq!(available, FUNDED_USDC_MINOR);
    assert_eq!(held, 0);
}
