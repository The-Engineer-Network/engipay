//! Concurrent transfer and withdrawal races against a real Postgres ledger.
//!
//! These tests need `DATABASE_URL` pointing at a database with every migration
//! applied. Run them with:
//! `DATABASE_URL=postgres://... cargo test -p engipay-api --test concurrent_transfers_db -- --ignored`
//!
//! Each test uses a fresh sender and recipient, so the ignored test can be
//! repeated without depending on cleanup from a previous run.

#![allow(clippy::arithmetic_side_effects, clippy::unwrap_used)]

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use engipay_api::auth::jwt::create_token;
use engipay_api::middleware::rate_limit::RateLimiter;
use engipay_api::{AppState, config::Config, router};
use engipay_core::{Asset, Money, UserId};
use engipay_ledger::postgres::PostgresLedgerStore;
use futures_util::future::join_all;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;

const USDC: i128 = 10_000_000;
const REQUEST_COUNT: usize = 20;
const REQUEST_AMOUNT: i128 = 5 * USDC;
const STARTING_BALANCE: i128 = 50 * USDC;

async fn setup() -> (axum::Router, sqlx::PgPool) {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let pool = PgPoolOptions::new()
        .max_connections(REQUEST_COUNT as u32 + 4)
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

async fn fund_user(pool: &sqlx::PgPool, user_id: Uuid, amount: i128) {
    PostgresLedgerStore::new(pool.clone())
        .deposit(
            UserId::from_uuid(user_id),
            Money::from_minor(Asset::Usdc, amount),
            &format!("concurrent-race-fund-{user_id}"),
        )
        .await
        .unwrap();
}

async fn balances(pool: &sqlx::PgPool, user_id: Uuid) -> (i128, i128) {
    PostgresLedgerStore::new(pool.clone())
        .get_user_balances(UserId::from_uuid(user_id))
        .await
        .unwrap()
        .into_iter()
        .find(|balance| balance.asset == Asset::Usdc)
        .map(|balance| (balance.available, balance.held))
        .unwrap()
}

async fn send(
    app: &axum::Router,
    token: &str,
    path: &str,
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
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn transfer_body(recipient: Uuid, reference: &str) -> Value {
    json!({
        "recipient": recipient,
        "asset": "USDC",
        "amount": "5",
        "reference": reference
    })
}

fn withdrawal_body() -> Value {
    let address = format!("0x00000000{}", Uuid::new_v4().simple());
    json!({
        "amount": REQUEST_AMOUNT,
        "estimated_network_fee": 0,
        "destination": &address[..42],
        "asset": "USDC",
        "chain": "base"
    })
}

async fn assert_zero_sum_for_users(pool: &sqlx::PgPool, user_ids: &[Uuid]) {
    let user_ids = user_ids.to_vec();
    let unbalanced_transactions: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::bigint
         FROM (
             SELECT postings.transaction_id, postings.asset
             FROM ledger_postings AS postings
             WHERE postings.transaction_id IN (
                 SELECT DISTINCT user_postings.transaction_id
                 FROM ledger_postings AS user_postings
                 WHERE user_postings.user_id = ANY($1)
             )
             GROUP BY postings.transaction_id, postings.asset
             HAVING SUM(postings.amount) <> 0
         ) AS unbalanced",
    )
    .bind(user_ids)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(unbalanced_transactions, 0);
}

fn assert_expected_statuses(results: &[(StatusCode, Value)]) {
    assert!(
        results
            .iter()
            .all(|(status, _)| *status == StatusCode::CREATED || status.is_client_error()),
        "race returned an unexpected server response: {results:?}"
    );
    assert!(
        results
            .iter()
            .any(|(status, _)| *status == StatusCode::CREATED),
        "at least one concurrent request should succeed: {results:?}"
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn concurrent_transfers_never_overspend_the_sender() {
    let (app, pool) = setup().await;
    let (sender_id, token) = user(&pool).await;
    let (recipient_id, _) = user(&pool).await;
    fund_user(&pool, sender_id, STARTING_BALANCE).await;
    let race_id = Uuid::new_v4();

    let requests = (0..REQUEST_COUNT).map(|index| {
        let app = app.clone();
        let token = token.clone();
        let reference = format!("transfer-race-{race_id}-{index}");
        async move { send(&app, &token, "/v1/transfers", transfer_body(recipient_id, &reference)).await }
    });
    let results = join_all(requests).await;
    assert_expected_statuses(&results);

    let (sender_available, sender_held) = balances(&pool, sender_id).await;
    let (recipient_available, recipient_held) = balances(&pool, recipient_id).await;

    assert_eq!(sender_held, 0);
    assert_eq!(recipient_held, 0);
    assert!(sender_available >= 0);
    assert!(recipient_available <= STARTING_BALANCE);
    assert_eq!(sender_available + recipient_available, STARTING_BALANCE);
    assert!(
        recipient_available < REQUEST_COUNT as i128 * REQUEST_AMOUNT,
        "every request succeeded even though the sender was underfunded"
    );

    assert_zero_sum_for_users(&pool, &[sender_id, recipient_id]).await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn concurrent_transfers_and_withdrawals_never_overspend_the_sender() {
    let (app, pool) = setup().await;
    let (sender_id, token) = user(&pool).await;
    let (recipient_id, _) = user(&pool).await;
    fund_user(&pool, sender_id, STARTING_BALANCE).await;
    let race_id = Uuid::new_v4();

    let transfer_requests = (0..REQUEST_COUNT / 2).map(|index| {
        let app = app.clone();
        let token = token.clone();
        let reference = format!("mixed-transfer-{race_id}-{index}");
        async move { send(&app, &token, "/v1/transfers", transfer_body(recipient_id, &reference)).await }
    });
    let withdrawal_requests = (0..REQUEST_COUNT / 2).map(|_| {
        let app = app.clone();
        let token = token.clone();
        async move { send(&app, &token, "/v1/withdrawals", withdrawal_body()).await }
    });
    let results = join_all(transfer_requests.chain(withdrawal_requests)).await;
    assert_expected_statuses(&results);

    let (sender_available, sender_held) = balances(&pool, sender_id).await;
    let (recipient_available, recipient_held) = balances(&pool, recipient_id).await;
    let requested_total = REQUEST_COUNT as i128 * REQUEST_AMOUNT;
    let actual_sent = STARTING_BALANCE - sender_available - sender_held;

    assert_eq!(recipient_held, 0);
    assert!(sender_available >= 0);
    assert!(sender_held >= 0);
    assert!(actual_sent >= 0);
    assert!(actual_sent <= STARTING_BALANCE);
    assert_eq!(sender_available + sender_held + recipient_available, STARTING_BALANCE);
    assert!(
        actual_sent < requested_total,
        "all concurrent transfers and withdrawals were accepted despite insufficient funds"
    );

    let withdrawal_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::bigint FROM withdrawals WHERE user_id = $1",
    )
    .bind(sender_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(sender_held, i128::from(withdrawal_rows) * REQUEST_AMOUNT);

    assert_zero_sum_for_users(&pool, &[sender_id, recipient_id]).await;
}
