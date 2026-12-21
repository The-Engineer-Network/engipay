//! Withdrawal creation through the real router and a real Postgres database.
//!
//! These tests need `DATABASE_URL` pointing at a database with every migration
//! applied. Run them with:
//! `DATABASE_URL=postgres://... cargo test -p engipay-api --test withdrawals_db -- --ignored`

#![allow(clippy::arithmetic_side_effects, clippy::unwrap_used)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use engipay_api::auth::jwt::create_token;
use engipay_api::middleware::rate_limit::RateLimiter;
use engipay_api::services::destination_screen::StaticBlockList;
use engipay_api::{AppState, config::Config, router};
use engipay_core::{Asset, Money, UserId};
use engipay_ledger::postgres::PostgresLedgerStore;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;

const USDC: i128 = 10_000_000;
const DAILY_LIMIT: i64 = 500 * 10_000_000;

async fn setup(blocked_destination: Option<&str>) -> (axum::Router, sqlx::PgPool) {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await
        .unwrap();

    let config = Config::for_tests();
    let mut state = AppState::with_fakes(Some(pool.clone()), config.clone(), RateLimiter::new());
    if let Some(destination) = blocked_destination {
        state.destination_screen = Arc::new(StaticBlockList::new([destination.to_owned()]));
    }

    (router(state, &config), pool)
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
            &format!("withdrawal-test-fund-{user_id}"),
        )
        .await
        .unwrap();
}

async fn usdc_balances(pool: &sqlx::PgPool, user_id: Uuid) -> (i128, i128) {
    let balance = PostgresLedgerStore::new(pool.clone())
        .get_user_balances(UserId::from_uuid(user_id))
        .await
        .unwrap()
        .into_iter()
        .find(|balance| balance.asset == Asset::Usdc)
        .unwrap();
    (balance.available, balance.held)
}

fn destination() -> String {
    // Base destinations are 0x followed by exactly 40 hexadecimal characters.
    format!("0x00000000{}", Uuid::new_v4().simple())
}

fn withdrawal_body(destination: &str, amount: i64, fee: i64) -> Value {
    json!({
        "amount": amount,
        "estimated_network_fee": fee,
        "destination": destination,
        "asset": "USDC",
        "chain": "base"
    })
}

async fn send(
    app: &axum::Router,
    token: &str,
    body: Value,
    idempotency_key: Option<&str>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method("POST")
        .uri("/v1/withdrawals")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(key) = idempotency_key {
        request = request.header("Idempotency-Key", key);
    }

    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn withdrawal_count(pool: &sqlx::PgPool, user_id: Uuid) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM withdrawals WHERE user_id = $1")
        .bind(user_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn successful_withdrawal_places_a_hold() {
    let (app, pool) = setup(None).await;
    let (user_id, token) = user(&pool).await;
    let starting_balance = 10 * USDC;
    let amount = 1_000_000_i64;
    let fee = 25_i64;
    fund_user(&pool, user_id, starting_balance).await;

    let (status, body) = send(
        &app,
        &token,
        withdrawal_body(&destination(), amount, fee),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["status"], "cooling_off");
    let withdrawal_id: Uuid = body["id"].as_str().unwrap().parse().unwrap();

    let (db_status, has_deadline, hold_reference): (String, bool, String) = sqlx::query_as(
        "SELECT status, cooling_off_until IS NOT NULL, hold_reference
         FROM withdrawals WHERE id = $1",
    )
    .bind(withdrawal_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(db_status, "cooling_off");
    assert!(has_deadline);
    assert!(hold_reference.starts_with("withdrawal:"));

    let (available, held) = usdc_balances(&pool, user_id).await;
    assert_eq!(available, starting_balance - i128::from(amount) - i128::from(fee));
    assert_eq!(held, i128::from(amount) + i128::from(fee));
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn insufficient_balance_does_not_create_a_withdrawal_or_hold() {
    let (app, pool) = setup(None).await;
    let (user_id, token) = user(&pool).await;
    let starting_balance = 1_000_i128;
    fund_user(&pool, user_id, starting_balance).await;

    let (status, body) = send(
        &app,
        &token,
        withdrawal_body(&destination(), 2_000, 10),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "bad_request");
    assert_eq!(withdrawal_count(&pool, user_id).await, 0);
    assert_eq!(usdc_balances(&pool, user_id).await, (starting_balance, 0));
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn withdrawal_over_daily_limit_is_rejected_before_the_hold() {
    let (app, pool) = setup(None).await;
    let (user_id, token) = user(&pool).await;
    let amount = DAILY_LIMIT + 1;
    let fee = 1_i64;
    let starting_balance = i128::from(amount) + i128::from(fee);
    fund_user(&pool, user_id, starting_balance).await;

    let (status, body) = send(
        &app,
        &token,
        withdrawal_body(&destination(), amount, fee),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "limit_exceeded");
    assert_eq!(withdrawal_count(&pool, user_id).await, 0);
    assert_eq!(usdc_balances(&pool, user_id).await, (starting_balance, 0));
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn blocked_destination_is_rejected_without_a_hold() {
    let blocked = "0xdeadbeef00000000000000000000000000000001";
    let (app, pool) = setup(Some(blocked)).await;
    let (user_id, token) = user(&pool).await;
    let starting_balance = USDC;
    fund_user(&pool, user_id, starting_balance).await;

    let (status, body) = send(
        &app,
        &token,
        withdrawal_body(blocked, 1_000_000, 1),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("blocked")
    );
    assert_eq!(withdrawal_count(&pool, user_id).await, 0);
    assert_eq!(usdc_balances(&pool, user_id).await, (starting_balance, 0));
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn first_use_of_a_destination_enters_cooling_off() {
    let (app, pool) = setup(None).await;
    let (user_id, token) = user(&pool).await;
    let starting_balance = 2 * USDC;
    fund_user(&pool, user_id, starting_balance).await;

    let (status, body) = send(
        &app,
        &token,
        withdrawal_body(&destination(), 1_000_000, 1),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["status"], "cooling_off");
    let withdrawal_id: Uuid = body["id"].as_str().unwrap().parse().unwrap();
    let deadline: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
        "SELECT cooling_off_until FROM withdrawals WHERE id = $1",
    )
    .bind(withdrawal_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(deadline.is_some());
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn high_value_withdrawal_is_queued_for_manual_review() {
    let (app, pool) = setup(None).await;
    let (user_id, token) = user(&pool).await;
    let threshold = Config::for_tests().withdrawal_review_threshold_minor;
    let amount = i64::try_from(threshold + 1).unwrap();
    let fee = 1_i64;
    let starting_balance = i128::from(amount) + i128::from(fee);
    fund_user(&pool, user_id, starting_balance).await;

    let (status, body) = send(
        &app,
        &token,
        withdrawal_body(&destination(), amount, fee),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["status"], "pending_manual_review");
    let withdrawal_id: Uuid = body["id"].as_str().unwrap().parse().unwrap();
    let (db_status, has_deadline): (String, bool) = sqlx::query_as(
        "SELECT status, cooling_off_until IS NOT NULL FROM withdrawals WHERE id = $1",
    )
    .bind(withdrawal_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(db_status, "pending_manual_review");
    assert!(!has_deadline);

    let (available, held) = usdc_balances(&pool, user_id).await;
    assert_eq!(available, 0);
    assert_eq!(held, starting_balance);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn frozen_account_is_rejected_before_a_hold() {
    let (app, pool) = setup(None).await;
    let (user_id, token) = user(&pool).await;
    let starting_balance = USDC;
    fund_user(&pool, user_id, starting_balance).await;
    sqlx::query("UPDATE user_profiles SET frozen = true WHERE id = $1")
        .bind(user_id)
        .execute(&pool)
        .await
        .unwrap();

    let (status, body) = send(
        &app,
        &token,
        withdrawal_body(&destination(), 1_000_000, 1),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "account_frozen");
    assert_eq!(withdrawal_count(&pool, user_id).await, 0);
    assert_eq!(usdc_balances(&pool, user_id).await, (starting_balance, 0));
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn idempotent_replay_creates_one_withdrawal_and_one_hold() {
    let (app, pool) = setup(None).await;
    let (user_id, token) = user(&pool).await;
    let starting_balance = 2 * USDC;
    let amount = 1_000_000_i64;
    let fee = 1_i64;
    fund_user(&pool, user_id, starting_balance).await;
    let body = withdrawal_body(&destination(), amount, fee);

    let (first_status, first_body) = send(&app, &token, body.clone(), Some("withdrawal-replay"))
        .await;
    let (replay_status, replay_body) = send(&app, &token, body, Some("withdrawal-replay")).await;

    assert_eq!(first_status, StatusCode::CREATED, "{first_body}");
    assert_eq!(replay_status, StatusCode::CREATED, "{replay_body}");
    assert_eq!(replay_body, first_body);
    assert_eq!(withdrawal_count(&pool, user_id).await, 1);
    assert_eq!(
        usdc_balances(&pool, user_id).await,
        (
            starting_balance - i128::from(amount) - i128::from(fee),
            i128::from(amount) + i128::from(fee)
        )
    );
}
