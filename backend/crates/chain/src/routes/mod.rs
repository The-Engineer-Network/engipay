//! The chain service's internal HTTP API.
//!
//! Everything here is `/internal/*`: the surface the API service calls to reach
//! the one process that can talk to a network. It is not exposed to browsers,
//! and it is mounted separately from the public `/v1` API on purpose — a
//! compromise of the API service must not automatically become a compromise of
//! the fee quoter and, later, of the signer.
//!
//! These endpoints are not exposed to the public internet. They are called
//! by the API service over a private network channel (loopback or container
//! networking) so it can obtain chain-specific data — such as fee estimates
//! and deposit address derivation — without holding any signing keys itself.

use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};

pub mod balances;
pub mod create_wallet;
pub mod estimate_fee;
pub mod transaction_status;

use crate::routes::estimate_fee::FeeOracle;

/// State every internal route receives.
#[derive(Clone)]
pub struct ChainHttpState {
    /// Where live fee data comes from. Behind a trait object so the handler can
    /// be tested without a node or an indexer.
    pub fees: Arc<dyn FeeOracle>,
    /// Shared secret the caller must supply in the `X-Internal-Token` header.
    ///
    /// `None` means no credential is required — only acceptable when the
    /// listener is verified to be loopback-only before the server starts.
    pub internal_token: Option<Arc<str>>,
    /// Optional database pool used by `/ready` to verify DB connectivity.
    pub db: Option<sqlx::PgPool>,
    /// Optional Stellar client for `/internal/transactions/stellar/{hash}`.
    pub stellar: Option<std::sync::Arc<crate::stellar::StellarClient>>,
    /// Optional state for `GET /internal/balances`.
    pub balances: Option<balances::BalancesState>,
    /// Optional worker-health registry used by `/healthz` to report whether
    /// each chain loop has ticked recently.
    pub workers: Option<Arc<crate::metrics::WorkerHealth>>,
}

impl ChainHttpState {
    pub fn new(fees: Arc<dyn FeeOracle>) -> Self {
        Self {
            fees,
            internal_token: None,
            db: None,
            stellar: None,
            balances: None,
            workers: None,
        }
    }

    /// Attach a shared-secret credential.  Every request to `/internal/*` must
    /// carry a matching `X-Internal-Token` header, compared in constant time.
    pub fn with_token(mut self, token: impl Into<Arc<str>>) -> Self {
        self.internal_token = Some(token.into());
        self
    }

    /// Attach a database pool so `/ready` can verify connectivity.
    pub fn with_db(mut self, pool: sqlx::PgPool) -> Self {
        self.db = Some(pool);
        self
    }

    /// Attach a Stellar client for transaction status lookups.
    pub fn with_stellar(mut self, client: crate::stellar::StellarClient) -> Self {
        self.stellar = Some(std::sync::Arc::new(client));
        self
    }

    /// Attach custody-balance state so `GET /internal/balances` works.
    pub fn with_balances(mut self, state: balances::BalancesState) -> Self {
        self.balances = Some(state);
        self
    }

    /// Attach the worker-health registry so `/healthz` can report loop liveness.
    pub fn with_workers(mut self, workers: Arc<crate::metrics::WorkerHealth>) -> Self {
        self.workers = Some(workers);
        self
    }
}

// ── Constant-time credential comparison ──────────────────────────────────────

/// Compares two byte slices in constant time to resist timing attacks.
///
/// Returns `true` only when both slices are identical. A length difference is
/// not a timing leak here because a credential with the wrong length is refused
/// before its bytes are compared.
fn ct_eq(expected: &[u8], provided: &[u8]) -> bool {
    if expected.len() != provided.len() {
        return false;
    }
    expected
        .iter()
        .zip(provided)
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

// ── Auth middleware ───────────────────────────────────────────────────────────

async fn auth(
    axum::extract::State(state): axum::extract::State<ChainHttpState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if let Some(expected) = &state.internal_token {
        let provided = request
            .headers()
            .get("x-internal-token")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !ct_eq(expected.as_bytes(), provided.as_bytes()) {
            return (
                StatusCode::UNAUTHORIZED,
                axum::Json(serde_json::json!({
                    "error": { "code": "unauthorized", "message": "missing or invalid X-Internal-Token" }
                })),
            )
                .into_response();
        }
    }
    next.run(request).await
}

// ── Health handlers ───────────────────────────────────────────────────────────

async fn live_handler() -> impl IntoResponse {
    StatusCode::OK
}

async fn ready_handler(State(state): State<ChainHttpState>) -> impl IntoResponse {
    if let Some(pool) = &state.db {
        match sqlx::query("SELECT 1").execute(pool).await {
            Ok(_) => StatusCode::OK,
            Err(_) => StatusCode::SERVICE_UNAVAILABLE,
        }
    } else {
        StatusCode::OK
    }
}

/// Reports whether every registered chain loop has ticked within the
/// configured staleness window.  Returns `503` with the stalled loop names
/// when any loop is unhealthy.
async fn healthz_handler(State(state): State<ChainHttpState>) -> impl IntoResponse {
    let Some(workers) = &state.workers else {
        return (StatusCode::OK, axum::Json(serde_json::json!({ "status": "ok" })))
            .into_response();
    };

    let report = workers.report();
    if report.stalled.is_empty() {
        (
            StatusCode::OK,
            axum::Json(serde_json::json!({
                "status": "ok",
                "loops": report.loops,
            })),
        )
            .into_response()
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(serde_json::json!({
                "status": "unhealthy",
                "stalled": report.stalled,
                "loops": report.loops,
            })),
        )
            .into_response()
    }
}

// ── Metrics handler ───────────────────────────────────────────────────────────

async fn metrics_handler() -> impl IntoResponse {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        crate::metrics::render(),
    )
}

// ── Metrics middleware (per-route instrumentation) ────────────────────────────

async fn track_request_metrics(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use std::sync::atomic::Ordering;

    let path = request.uri().path().to_owned();
    let start = std::time::Instant::now();
    let response = next.run(request).await;
    let elapsed_us = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);

    match path.as_str() {
        "/internal/estimate-fee" => {
            crate::metrics::REQUESTS_ESTIMATE_FEE.fetch_add(1, Ordering::Relaxed);
            crate::metrics::DURATION_US_ESTIMATE_FEE.fetch_add(elapsed_us, Ordering::Relaxed);
        }
        "/internal/create-wallet" => {
            crate::metrics::REQUESTS_CREATE_WALLET.fetch_add(1, Ordering::Relaxed);
            crate::metrics::DURATION_US_CREATE_WALLET.fetch_add(elapsed_us, Ordering::Relaxed);
        }
        _ => {}
    }

    response
}

// ── Public router constructors ────────────────────────────────────────────────

/// The chain service's router, with no credential requirement.
///
/// Used in tests and as a convenience wrapper when the listener is verified to
/// be loopback-only.  For production use in `serve()` and `watch()`, prefer
/// [`router_with_state`] so a token can be attached.
pub fn router(fees: Arc<dyn FeeOracle>) -> Router {
    router_with_state(ChainHttpState::new(fees))
}

/// The chain service's router built from a fully-configured [`ChainHttpState`].
///
/// The `/metrics` endpoint is always available and requires no credential.
/// The `/internal/*` routes are guarded by the token in `state` when one is
/// set.
pub fn router_with_state(state: ChainHttpState) -> Router {
    Router::new()
        .route("/live", get(live_handler))
        .route("/metrics", get(metrics_handler))
        .merge(health_router(state.clone()))
        .merge(internal(state))
}

fn health_router(state: ChainHttpState) -> Router {
    Router::new()
        .route("/ready", get(ready_handler))
        .route("/healthz", get(healthz_handler))
        .with_state(state)
}

/// Routes only the API service may call.
fn internal(state: ChainHttpState) -> Router {
    let tx_state = transaction_status::TransactionStatusState {
        stellar: state.stellar.clone(),
    };
    let balances_state = state
        .balances
        .clone()
        .unwrap_or_else(balances::BalancesState::new);
    Router::new()
        .route("/internal/estimate-fee", post(estimate_fee::estimate_fee))
        .route(
            "/internal/transactions/:chain/:hash",
            get(transaction_status::get_transaction_status).with_state(tx_state),
        )
        .route(
            "/internal/balances",
            get(balances::get_balances).with_state(balances_state),
        )
        .route(
            "/internal/create-wallet",
            post(create_wallet::create_wallet),
        )
        .layer(axum::middleware::from_fn_with_state(state.clone(), auth))
        .layer(axum::middleware::from_fn(track_request_metrics))
        .with_state(state)
}
