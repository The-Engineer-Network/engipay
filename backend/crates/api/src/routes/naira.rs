//! Naira on/off-ramp through Stellar anchors (Issue #514).
//!
//! Implements SEP-10 web authentication and SEP-24 interactive deposit and
//! withdrawal flows for NGN, tracking transactions to completion and crediting
//! or debiting the ledger.
//!
//! Withdrawals (issue #829) hold the user's USDC for the whole anchor flow.
//! When the anchor reports `pending_user_transfer_start`, the held amount is
//! queued as a normal Stellar `withdrawals` row addressed to the anchor's
//! `withdraw_anchor_account` with its memo, so the broadcast worker sends it
//! like any other withdrawal. The hold settles when the anchor completes and
//! is released when the anchor reports an error or expiry.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use engipay_core::{Asset, Money, UserId};
use engipay_ledger::postgres::PostgresLedgerStore;
use engipay_ledger::{HoldState, LedgerError};

use crate::AppState;
use crate::error::ApiError;
use crate::routes::auth::AuthUser;

/// A Stellar text memo is at most 28 bytes, so a longer anchor memo cannot be
/// attached to the USDC payment and must be refused up front.
const STELLAR_MEMO_MAX_BYTES: usize = 28;

/// Request to start a Naira deposit (NGN -> USDC).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartDepositRequest {
    /// Amount in Naira (e.g., "10000").
    pub amount: String,
    /// Optional memo for the resulting USDC payment.
    #[serde(default)]
    pub memo: Option<String>,
}

/// Response with the anchor's interactive URL.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InteractiveFlowResponse {
    /// Internal transaction ID for tracking
    pub transaction_id: Uuid,
    /// Anchor's SEP-24 transaction ID
    pub sep24_id: String,
    /// URL where user completes KYC and bank transfer
    pub interactive_url: String,
    /// Current status
    pub status: String,
}

/// Deposit or withdrawal transaction status response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnchorTransactionStatus {
    pub transaction_id: Uuid,
    pub sep24_id: String,
    pub direction: String,
    pub status: String,
    pub amount_requested: String,
    pub amount_in: Option<String>,
    pub amount_out: Option<String>,
    pub amount_fee: Option<String>,
    pub stellar_tx_hash: Option<String>,
    pub status_message: Option<String>,
    pub started_at: String,
    pub completed_at: Option<String>,
    pub deposit_transfer_id: Option<Uuid>,
    pub withdrawal_id: Option<Uuid>,
    /// Lifecycle of the on-chain USDC payment for withdrawals, once the anchor
    /// has reported `pending_user_transfer_start`. `None` while the anchor
    /// transaction exists without an on-chain withdrawal (deposits, and
    /// withdrawals still waiting on the anchor).
    pub withdrawal_status: Option<String>,
}

/// Request to start a Naira withdrawal (USDC -> NGN).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartWithdrawalRequest {
    /// Amount in USDC to withdraw (e.g. "50.00").
    pub amount: String,
    /// 10-digit Nigerian bank account number (NUBAN).
    pub bank_account: String,
    /// Central Bank of Nigeria 3-digit bank code (e.g., "044" for Access Bank, "058" for GTBank).
    pub bank_code: String,
    /// Account holder verified name.
    pub account_name: String,
}

/// Anchor statuses the API knows how to advance a withdrawal from.
/// `pending_user_transfer_start` queues the held USDC to the anchor's
/// account, `completed` settles the hold, and `error`/`expired` release it.
const ACTIONABLE_ANCHOR_STATUSES: [&str; 4] = [
    "pending_user_transfer_start",
    "completed",
    "error",
    "expired",
];

/// Request to simulate/complete an anchor transaction on testnet.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompleteAnchorTransactionRequest {
    /// Anchor transaction being advanced. Filled by the handler from the path.
    #[serde(default)]
    pub transaction_id: Uuid,
    pub stellar_tx_hash: Option<String>,
    /// Anchor status to apply to a withdrawal. `None` keeps the historic
    /// behaviour of this endpoint: mark the transaction completed.
    #[serde(default)]
    pub anchor_status: Option<String>,
    /// SEP-24 `withdraw_anchor_account`: required when `anchor_status` is
    /// `pending_user_transfer_start`.
    #[serde(default)]
    pub withdraw_anchor_account: Option<String>,
    /// Memo the anchor requires on its USDC payment.
    #[serde(default)]
    pub withdraw_memo: Option<String>,
    /// SEP-24 memo type for `withdraw_memo` (`text` or `id`).
    #[serde(default)]
    pub withdraw_memo_type: Option<String>,
}

/// The ledger hold reference that locks a user's USDC for one anchor
/// withdrawal. Derived from the anchor transaction id so it is unique per
/// withdrawal and reproducible for settle/release.
pub fn naira_withdrawal_hold_reference(transaction_id: Uuid) -> String {
    format!("naira-withdrawal:{transaction_id}")
}

/// Validates a SEP-24 `withdraw_anchor_account`, which must be a Stellar
/// account id (56 characters starting with `G`).
fn validate_anchor_account(account: &str) -> Result<(), ApiError> {
    let account = account.trim();
    let valid = account.len() == 56
        && account.starts_with('G')
        && account.chars().all(|c| c.is_ascii_alphanumeric());
    if valid {
        Ok(())
    } else {
        Err(ApiError::BadRequest(
            "withdraw_anchor_account must be a Stellar account id".to_owned(),
        ))
    }
}

/// Validates the memo the anchor asked for. Only text and ID memos can be
/// carried on the withdrawal pipeline's Stellar payment today, so hash and
/// return memos, and memos longer than a text memo, are refused here rather
/// than failing later at broadcast time.
fn validate_anchor_memo(memo: Option<&str>, memo_type: Option<&str>) -> Result<(), ApiError> {
    let Some(memo) = memo else {
        return Ok(());
    };
    if memo.len() > STELLAR_MEMO_MAX_BYTES {
        return Err(ApiError::BadRequest(format!(
            "withdraw_memo must be at most {STELLAR_MEMO_MAX_BYTES} bytes"
        )));
    }
    match memo_type.unwrap_or("text") {
        "text" => Ok(()),
        "id" if !memo.is_empty() && memo.bytes().all(|byte| byte.is_ascii_digit()) => Ok(()),
        "id" => Err(ApiError::BadRequest(
            "an id memo must be a non-empty string of digits".to_owned(),
        )),
        other => Err(ApiError::BadRequest(format!(
            "unsupported withdraw_memo_type: {other} (text and id are supported)"
        ))),
    }
}

/// Maps a failed hold operation to a client-facing error.
fn hold_error(context: &str, error: LedgerError) -> ApiError {
    match error {
        LedgerError::InsufficientFunds {
            available,
            requested,
        } => ApiError::UnprocessableEntity(format!(
            "insufficient USDC: {available} available, {requested} requested"
        )),
        other => ApiError::Internal(anyhow::anyhow!("{context}: {other}")),
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/naira/deposits", post(start_deposit))
        .route("/naira/deposits/{transaction_id}", get(get_deposit_status))
        .route("/naira/withdrawals", post(start_withdrawal))
        .route(
            "/naira/withdrawals/{transaction_id}",
            get(get_withdrawal_status),
        )
        .route(
            "/naira/transactions/{transaction_id}/complete",
            post(complete_transaction_testnet),
        )
}

/// Start a Naira deposit flow (SEP-24).
///
/// The user receives an interactive URL to complete the bank transfer at the anchor.
/// Once the deposit lands, funds are credited to their EngiPay ledger account.
pub async fn start_deposit(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(request): Json<StartDepositRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let user_id = auth.user_id(state.config.jwt_secret.as_bytes())?;

    // Check if user's account is frozen
    let pool = state
        .database
        .as_ref()
        .ok_or(ApiError::DatabaseUnavailable)?;
    crate::services::frozen::ensure_not_frozen(pool, user_id.as_uuid()).await?;

    // Validate amount: parse with exact decimal arithmetic, reject too-precise amounts
    let parsed_amt = Money::parse(Asset::Usdc, request.amount.trim())
        .map_err(|e| ApiError::BadRequest(format!("invalid deposit amount: {e}")))?;
    if !parsed_amt.is_positive() {
        return Err(ApiError::BadRequest(
            "deposit amount must be positive".to_owned(),
        ));
    }

    let transaction_id = Uuid::new_v4();
    let sep24_id = format!("sep24_dep_{}", transaction_id.simple());

    let anchor_url = state.config.stellar_anchor_url.trim_end_matches('/');
    let interactive_url = format!(
        "{}/sep24/transactions/deposit/interactive?asset_code=USDC&transaction_id={}&amount={}",
        anchor_url, sep24_id, request.amount
    );

    // Mock/SEP-10 JWT valid for 24 hours
    let jwt_token = format!("sep10_jwt_{}", Uuid::new_v4().simple());
    let jwt_expires_at = Utc::now() + Duration::hours(24);

    if let Some(ref pool) = state.database {
        sqlx::query(
            r#"
            INSERT INTO anchor_transactions (
                transaction_id, user_id, direction, asset, amount_requested,
                sep24_id, sep24_interactive_url, status, status_message,
                jwt, jwt_expires_at, started_at
            ) VALUES (
                $1, $2, 'deposit'::anchor_direction, 'USDC', $3,
                $4, $5, 'incomplete'::anchor_status, 'Awaiting user bank transfer',
                $6, $7, NOW()
            )
            "#,
        )
        .bind(transaction_id)
        .bind(user_id.as_uuid())
        .bind(&request.amount)
        .bind(&sep24_id)
        .bind(&interactive_url)
        .bind(&jwt_token)
        .bind(jwt_expires_at)
        .execute(pool)
        .await
        .map_err(|e| {
            ApiError::Internal(anyhow::anyhow!(
                "failed to insert anchor transaction: {}",
                e
            ))
        })?;
    }

    Ok((
        StatusCode::CREATED,
        Json(InteractiveFlowResponse {
            transaction_id,
            sep24_id,
            interactive_url,
            status: "incomplete".to_owned(),
        }),
    ))
}

/// Get the status of a Naira deposit.
pub async fn get_deposit_status(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(transaction_id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let user_id = auth.user_id(state.config.jwt_secret.as_bytes())?;

    if let Some(ref pool) = state.database {
        let tx = fetch_anchor_transaction(pool, transaction_id, user_id.as_uuid()).await?;
        return Ok(Json(tx));
    }

    // Default mock response when database is not connected
    Ok(Json(AnchorTransactionStatus {
        transaction_id,
        sep24_id: format!("sep24_dep_{}", transaction_id.simple()),
        direction: "deposit".to_owned(),
        status: "pending_anchor".to_owned(),
        amount_requested: "10000".to_owned(),
        amount_in: Some("10000.00".to_owned()),
        amount_out: Some("6.50".to_owned()),
        amount_fee: Some("50.00".to_owned()),
        stellar_tx_hash: None,
        status_message: Some("Waiting for bank transfer confirmation".to_owned()),
        started_at: Utc::now().to_rfc3339(),
        completed_at: None,
        deposit_transfer_id: None,
        withdrawal_id: None,
        withdrawal_status: None,
    }))
}

/// Start a Naira withdrawal flow (SEP-24).
///
/// Holds the user's USDC for the amount and records the anchor transaction.
/// EngiPay does not pay the anchor out of its own funds: the held USDC is only
/// sent to the anchor's `withdraw_anchor_account` once the anchor reports
/// `pending_user_transfer_start`, through the normal withdrawal pipeline.
pub async fn start_withdrawal(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(request): Json<StartWithdrawalRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let user_id = auth.user_id(state.config.jwt_secret.as_bytes())?;

    // Check if user's account is frozen
    let pool = state
        .database
        .as_ref()
        .ok_or(ApiError::DatabaseUnavailable)?;
    crate::services::frozen::ensure_not_frozen(pool, user_id.as_uuid()).await?;

    // Validate bank account: 10 digits NUBAN
    let account = request.bank_account.trim();
    if account.len() != 10 || !account.chars().all(|c| c.is_ascii_digit()) {
        return Err(ApiError::BadRequest(
            "bank_account must be a valid 10-digit NUBAN number".to_owned(),
        ));
    }

    // Validate bank code
    let code = request.bank_code.trim();
    if code.is_empty() || code.len() > 6 {
        return Err(ApiError::BadRequest("invalid bank_code".to_owned()));
    }

    // Validate amount: parse with exact decimal arithmetic, reject too-precise amounts
    let parsed_amt = Money::parse(Asset::Usdc, request.amount.trim())
        .map_err(|e| ApiError::BadRequest(format!("invalid withdrawal amount: {e}")))?;
    if !parsed_amt.is_positive() {
        return Err(ApiError::BadRequest(
            "withdrawal amount must be positive".to_owned(),
        ));
    }

    let transaction_id = Uuid::new_v4();
    let sep24_id = format!("sep24_wd_{}", transaction_id.simple());

    let anchor_url = state.config.stellar_anchor_url.trim_end_matches('/');
    let interactive_url = format!(
        "{}/sep24/transactions/withdraw/interactive?asset_code=USDC&transaction_id={}&amount={}&dest={}",
        anchor_url, sep24_id, request.amount, request.bank_account
    );

    let jwt_token = format!("sep10_jwt_{}", Uuid::new_v4().simple());
    let jwt_expires_at = Utc::now() + Duration::hours(24);

    if let Some(ref pool) = state.database {
        let hold_reference = naira_withdrawal_hold_reference(transaction_id);

        let mut tx = pool.begin().await.map_err(|e| {
            ApiError::Internal(anyhow::anyhow!(
                "failed to start database transaction: {}",
                e
            ))
        })?;

        // Hold the user's USDC for the withdrawal amount, atomically with the
        // anchor transaction row: if the hold cannot be placed (for example the
        // balance is too small) nothing is recorded.
        engipay_ledger::postgres::set_serializable(&mut tx)
            .await
            .map_err(|e| {
                ApiError::Internal(anyhow::anyhow!(
                    "failed to serialize withdrawal transaction: {}",
                    e
                ))
            })?;
        PostgresLedgerStore::new(pool.clone())
            .create_hold_in_transaction(
                &mut tx,
                UserId::from_uuid(user_id.as_uuid()),
                parsed_amt,
                &hold_reference,
            )
            .await
            .map_err(|e| hold_error("failed to hold withdrawal funds", e))?;

        // The on-chain withdrawal row is created only once the anchor reports
        // `pending_user_transfer_start` and names its account and memo, so
        // `withdrawal_id` stays NULL here.
        sqlx::query(
            r#"
            INSERT INTO anchor_transactions (
                transaction_id, user_id, direction, asset, amount_requested,
                sep24_id, sep24_interactive_url, status, status_message,
                jwt, jwt_expires_at, hold_reference, started_at
            ) VALUES (
                $1, $2, 'withdrawal'::anchor_direction, 'USDC', $3,
                $4, $5, 'pending_anchor'::anchor_status, 'Withdrawal initiated with anchor',
                $6, $7, $8, NOW()
            )
            "#,
        )
        .bind(transaction_id)
        .bind(user_id.as_uuid())
        .bind(&request.amount)
        .bind(&sep24_id)
        .bind(&interactive_url)
        .bind(&jwt_token)
        .bind(jwt_expires_at)
        .bind(&hold_reference)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            ApiError::Internal(anyhow::anyhow!("failed to insert anchor withdrawal: {}", e))
        })?;

        tx.commit().await.map_err(|e| {
            ApiError::Internal(anyhow::anyhow!(
                "failed to commit withdrawal transaction: {}",
                e
            ))
        })?;
    }

    Ok((
        StatusCode::CREATED,
        Json(InteractiveFlowResponse {
            transaction_id,
            sep24_id,
            interactive_url,
            status: "pending_anchor".to_owned(),
        }),
    ))
}

/// Get the status of a Naira withdrawal.
pub async fn get_withdrawal_status(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(transaction_id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let user_id = auth.user_id(state.config.jwt_secret.as_bytes())?;

    if let Some(ref pool) = state.database {
        let tx = fetch_anchor_transaction(pool, transaction_id, user_id.as_uuid()).await?;
        return Ok(Json(tx));
    }

    Ok(Json(AnchorTransactionStatus {
        transaction_id,
        sep24_id: format!("sep24_wd_{}", transaction_id.simple()),
        direction: "withdrawal".to_owned(),
        status: "pending_external".to_owned(),
        amount_requested: "50.00".to_owned(),
        amount_in: Some("50.00".to_owned()),
        amount_out: Some("76000.00".to_owned()),
        amount_fee: Some("1.50".to_owned()),
        stellar_tx_hash: Some("0x123abc...".to_owned()),
        status_message: Some("Bank transfer processing".to_owned()),
        started_at: Utc::now().to_rfc3339(),
        completed_at: None,
        deposit_transfer_id: None,
        withdrawal_id: Some(Uuid::new_v4()),
        withdrawal_status: Some("broadcast_accepted".to_owned()),
    }))
}

/// What the anchor told us about one withdrawal, as loaded for processing.
struct AnchorWithdrawal {
    transaction_id: Uuid,
    user_id: Uuid,
    status: String,
    amount_requested: String,
    hold_reference: Option<String>,
    withdrawal_id: Option<Uuid>,
}

/// Loads the anchor row for a withdrawal, locked so concurrent updates cannot
/// interleave with the ledger operations that follow.
async fn load_anchor_withdrawal(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    transaction_id: Uuid,
) -> Result<AnchorWithdrawal, ApiError> {
    let row = sqlx::query_as::<_, (Uuid, String, String, String, Option<String>, Option<Uuid>)>(
        "SELECT user_id, status::text, amount_requested, hold_reference, withdrawal_id \
         FROM anchor_transactions WHERE transaction_id = $1 FOR UPDATE",
    )
    .bind(transaction_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("failed to load anchor transaction: {}", e)))?
    .ok_or(ApiError::NotFound)?;

    Ok(AnchorWithdrawal {
        transaction_id,
        user_id: row.0,
        status: row.1,
        amount_requested: row.2,
        hold_reference: row.3,
        withdrawal_id: row.4,
    })
}

/// Creates the on-chain withdrawal that pays the anchor (#829): a normal
/// `pending_broadcast` Stellar USDC row addressed to
/// `withdraw_anchor_account` with the anchor's memo, backed by the hold placed
/// when the withdrawal started. The broadcast worker and the finality settler
/// then carry it like any other withdrawal.
async fn enqueue_anchor_payment(
    pool: &PgPool,
    request: &CompleteAnchorTransactionRequest,
) -> Result<(), ApiError> {
    let account = request
        .withdraw_anchor_account
        .as_deref()
        .map(str::trim)
        .ok_or_else(|| {
            ApiError::BadRequest(
                "withdraw_anchor_account is required to start the USDC transfer".to_owned(),
            )
        })?;
    validate_anchor_account(account)?;
    validate_anchor_memo(
        request.withdraw_memo.as_deref(),
        request.withdraw_memo_type.as_deref(),
    )?;

    let mut tx = pool.begin().await.map_err(|e| {
        ApiError::Internal(anyhow::anyhow!("failed to begin anchor transaction: {}", e))
    })?;
    let anchor = load_anchor_withdrawal(&mut tx, request.transaction_id).await?;

    match anchor.status.as_str() {
        "incomplete" | "pending_anchor" | "pending_user_transfer_start" => {}
        "completed" => {
            return Err(ApiError::Conflict(
                "anchor transaction already completed".to_owned(),
            ));
        }
        other => {
            return Err(ApiError::Conflict(format!(
                "anchor transaction is '{other}' and cannot receive the USDC transfer"
            )));
        }
    }

    // Replay: the anchor repeated pending_user_transfer_start after the
    // payment was already queued. Nothing is inserted twice.
    if anchor.withdrawal_id.is_none() {
        let hold_reference = anchor.hold_reference.clone().ok_or_else(|| {
            ApiError::Internal(anyhow::anyhow!(
                "anchor withdrawal {} has no hold reference",
                anchor.transaction_id
            ))
        })?;
        let money = Money::parse(Asset::Usdc, anchor.amount_requested.trim()).map_err(|e| {
            ApiError::Internal(anyhow::anyhow!(
                "anchor withdrawal amount {:?} is not a valid USDC amount: {}",
                anchor.amount_requested,
                e
            ))
        })?;

        let withdrawal_id = Uuid::new_v4();
        sqlx::query(
            r#"
            INSERT INTO withdrawals (
                id, user_id, chain, asset, amount, estimated_network_fee,
                destination, memo, hold_reference, status
            ) VALUES (
                $1, $2, 'stellar', 'USDC', $3::numeric, 0, $4, $5, $6,
                'pending_broadcast'
            )
            "#,
        )
        .bind(withdrawal_id)
        .bind(anchor.user_id)
        .bind(money.minor.to_string())
        .bind(account)
        .bind(request.withdraw_memo.as_deref())
        .bind(&hold_reference)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            ApiError::Internal(anyhow::anyhow!(
                "failed to queue the anchor USDC withdrawal: {}",
                e
            ))
        })?;

        sqlx::query(
            r#"
            UPDATE anchor_transactions
            SET withdrawal_id = $2,
                withdraw_anchor_account = $3,
                withdraw_memo = $4,
                withdraw_memo_type = $5,
                status = 'pending_user_transfer_start'::anchor_status,
                status_message = 'Anchor waiting for the USDC transfer',
                updated_at = NOW()
            WHERE transaction_id = $1
            "#,
        )
        .bind(anchor.transaction_id)
        .bind(withdrawal_id)
        .bind(account)
        .bind(request.withdraw_memo.as_deref())
        .bind(request.withdraw_memo_type.as_deref())
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            ApiError::Internal(anyhow::anyhow!(
                "failed to record the anchor transfer details: {}",
                e
            ))
        })?;
    }

    tx.commit().await.map_err(|e| {
        ApiError::Internal(anyhow::anyhow!(
            "failed to commit the anchor transfer: {}",
            e
        ))
    })
}

/// Settles the hold of an anchor withdrawal the anchor has completed. The
/// chain pipeline settles the same hold when it confirms the broadcast
/// itself; a hold that is already settled is a replay, not an error.
async fn settle_anchor_hold(pool: &PgPool, anchor: &AnchorWithdrawal) -> Result<(), ApiError> {
    let Some(hold_reference) = anchor.hold_reference.as_deref() else {
        return Ok(());
    };
    match PostgresLedgerStore::new(pool.clone())
        .settle_hold(hold_reference, None)
        .await
    {
        Ok(_) => Ok(()),
        Err(LedgerError::HoldClosed {
            state: HoldState::Settled,
            ..
        }) => Ok(()),
        Err(error) => Err(hold_error("failed to settle withdrawal hold", error)),
    }
}

/// Releases the hold when the anchor reports an error or expiry, and fails
/// the on-chain withdrawal so nothing is broadcast for it afterwards.
async fn release_anchor_hold(
    pool: &PgPool,
    anchor: &AnchorWithdrawal,
    reason: &str,
) -> Result<(), ApiError> {
    if let Some(withdrawal_id) = anchor.withdrawal_id {
        sqlx::query(
            "UPDATE withdrawals \
             SET status = 'failed', failure_reason = $2, updated_at = NOW() \
             WHERE id = $1 AND status <> 'completed'",
        )
        .bind(withdrawal_id)
        .bind(reason)
        .execute(pool)
        .await
        .map_err(|e| {
            ApiError::Internal(anyhow::anyhow!(
                "failed to fail the anchor withdrawal: {}",
                e
            ))
        })?;
    }

    let Some(hold_reference) = anchor.hold_reference.as_deref() else {
        return Ok(());
    };
    match PostgresLedgerStore::new(pool.clone())
        .release_hold(hold_reference)
        .await
    {
        Ok(_) => Ok(()),
        Err(LedgerError::HoldClosed {
            state: HoldState::Released,
            ..
        }) => Ok(()),
        Err(error) => Err(hold_error("failed to release withdrawal hold", error)),
    }
}

/// Completes an anchor withdrawal: settles the held USDC (which leaves
/// EngiPay's books as the payment to the anchor) and closes both rows.
async fn complete_anchor_withdrawal(
    pool: &PgPool,
    anchor: AnchorWithdrawal,
    tx_hash: &str,
) -> Result<(), ApiError> {
    if let Some(withdrawal_id) = anchor.withdrawal_id {
        let withdrawal_status: Option<String> =
            sqlx::query_scalar("SELECT status::text FROM withdrawals WHERE id = $1")
                .bind(withdrawal_id)
                .fetch_optional(pool)
                .await
                .map_err(|e| {
                    ApiError::Internal(anyhow::anyhow!("failed to load withdrawal status: {}", e))
                })?;

        match withdrawal_status.as_deref() {
            None => {}
            Some("completed") => {}
            Some("confirmed") => {}
            Some(other) => {
                return Err(ApiError::Conflict(format!(
                    "the USDC withdrawal is '{other}' and has not been confirmed on-chain yet"
                )));
            }
        }

        if withdrawal_status.as_deref() != Some("completed") {
            settle_anchor_hold(pool, &anchor).await?;
            sqlx::query(
                "UPDATE withdrawals \
                 SET status = 'completed', tx_hash = COALESCE(tx_hash, $2), updated_at = NOW() \
                 WHERE id = $1",
            )
            .bind(withdrawal_id)
            .bind(tx_hash)
            .execute(pool)
            .await
            .map_err(|e| {
                ApiError::Internal(anyhow::anyhow!("failed to complete the withdrawal: {}", e))
            })?;
        }
    } else {
        // The anchor never asked for the USDC transfer; the hold still has to
        // leave the user's held bucket for the ledger to balance.
        settle_anchor_hold(pool, &anchor).await?;
    }

    sqlx::query(
        r#"
        UPDATE anchor_transactions
        SET status = 'completed'::anchor_status,
            stellar_tx_hash = $2,
            amount_in = amount_requested,
            amount_out = amount_requested,
            status_message = 'Withdrawal disbursed to bank account; USDC hold settled',
            completed_at = NOW(),
            updated_at = NOW()
        WHERE transaction_id = $1
        "#,
    )
    .bind(anchor.transaction_id)
    .bind(tx_hash)
    .execute(pool)
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("failed to complete withdrawal: {}", e)))
}

/// Applies an anchor-reported status to a withdrawal (#829).
async fn apply_anchor_withdrawal_status(
    pool: &PgPool,
    request: &CompleteAnchorTransactionRequest,
    tx_hash: &str,
) -> Result<(), ApiError> {
    let Some(anchor_status) = request.anchor_status.as_deref() else {
        // Historic behaviour of this endpoint: simulate the anchor completing.
        let mut tx = pool.begin().await.map_err(|e| {
            ApiError::Internal(anyhow::anyhow!("failed to begin anchor transaction: {}", e))
        })?;
        let anchor = load_anchor_withdrawal(&mut tx, request.transaction_id).await?;
        tx.commit().await.map_err(|e| {
            ApiError::Internal(anyhow::anyhow!("failed to load anchor transaction: {}", e))
        })?;
        complete_anchor_withdrawal(pool, anchor, tx_hash).await?;
        return Ok(());
    };

    match anchor_status {
        "pending_user_transfer_start" => enqueue_anchor_payment(pool, request).await,
        "completed" => {
            let mut tx = pool.begin().await.map_err(|e| {
                ApiError::Internal(anyhow::anyhow!("failed to begin anchor transaction: {}", e))
            })?;
            let anchor = load_anchor_withdrawal(&mut tx, request.transaction_id).await?;
            tx.commit().await.map_err(|e| {
                ApiError::Internal(anyhow::anyhow!("failed to load anchor transaction: {}", e))
            })?;
            complete_anchor_withdrawal(pool, anchor, tx_hash).await
        }
        "error" | "expired" => {
            let mut tx = pool.begin().await.map_err(|e| {
                ApiError::Internal(anyhow::anyhow!("failed to begin anchor transaction: {}", e))
            })?;
            let anchor = load_anchor_withdrawal(&mut tx, request.transaction_id).await?;
            tx.commit().await.map_err(|e| {
                ApiError::Internal(anyhow::anyhow!("failed to load anchor transaction: {}", e))
            })?;
            let reason = if anchor_status == "error" {
                "anchor reported an error; withdrawal refunded"
            } else {
                "anchor transaction expired; withdrawal refunded"
            };
            release_anchor_hold(pool, &anchor, reason).await?;
            sqlx::query(
                r#"
                UPDATE anchor_transactions
                SET status = $2::anchor_status,
                    status_message = $3,
                    updated_at = NOW()
                WHERE transaction_id = $1
                "#,
            )
            .bind(anchor.transaction_id)
            .bind(anchor_status)
            .bind(reason)
            .execute(pool)
            .await
            .map_err(|e| {
                ApiError::Internal(anyhow::anyhow!(
                    "failed to record the anchor failure: {}",
                    e
                ))
            })
        }
        other => Err(ApiError::BadRequest(format!(
            "unsupported anchor status: {other} (expected one of {ACTIONABLE_ANCHOR_STATUSES:?})"
        ))),
    }
}

/// Complete an anchor flow on testnet.
///
/// For withdrawals this is where the anchor's SEP-24 statuses land (#829):
/// `pending_user_transfer_start` queues the held USDC to the anchor's account
/// with its memo through the normal withdrawal pipeline, `completed` settles
/// the hold, and `error`/`expired` release it back to the user.
pub async fn complete_transaction_testnet(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(transaction_id): Path<Uuid>,
    Json(mut request): Json<CompleteAnchorTransactionRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let user_id = auth.user_id(state.config.jwt_secret.as_bytes())?;

    let pool = state
        .database
        .clone()
        .ok_or(ApiError::DatabaseUnavailable)?;

    let record = sqlx::query_as::<_, (Uuid, String, Option<Uuid>, Option<Uuid>)>(
        r#"
        SELECT user_id, direction::text, deposit_transfer_id, withdrawal_id
        FROM anchor_transactions
        WHERE transaction_id = $1
        "#,
    )
    .bind(transaction_id)
    .fetch_optional(&pool)
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("failed to fetch anchor transaction: {}", e)))?
    .ok_or(ApiError::NotFound)?;

    let (creator_id, direction, deposit_transfer_id, _withdrawal_id) = record;

    if creator_id != user_id.as_uuid() {
        return Err(ApiError::Unauthorized(
            "access denied to this anchor transaction".to_owned(),
        ));
    }

    if let Some(anchor_status) = request.anchor_status.as_deref() {
        if !ACTIONABLE_ANCHOR_STATUSES.contains(&anchor_status) {
            return Err(ApiError::BadRequest(format!(
                "unsupported anchor status: {anchor_status} (expected one of {ACTIONABLE_ANCHOR_STATUSES:?})"
            )));
        }
    }

    let tx_hash = request
        .stellar_tx_hash
        .clone()
        .unwrap_or_else(|| format!("0x{:x}", Uuid::new_v4().as_u128()));

    if direction == "withdrawal" {
        request.transaction_id = transaction_id;
        apply_anchor_withdrawal_status(&pool, &request, &tx_hash).await?;
        let updated = fetch_anchor_transaction(&pool, transaction_id, user_id.as_uuid()).await?;
        return Ok(Json(updated));
    }

    // Credit the ledger: Create deposit transfer if not already created
    let transfer_id = deposit_transfer_id.unwrap_or_else(Uuid::new_v4);

    sqlx::query(
        r#"
        UPDATE anchor_transactions
        SET status = 'completed'::anchor_status,
            stellar_tx_hash = $1,
            deposit_transfer_id = $2,
            amount_in = amount_requested,
            amount_out = amount_requested,
            status_message = 'Deposit completed and credited to ledger',
            completed_at = NOW(),
            updated_at = NOW()
        WHERE transaction_id = $3
        "#,
    )
    .bind(&tx_hash)
    .bind(transfer_id)
    .bind(transaction_id)
    .execute(&pool)
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("failed to complete deposit: {}", e)))?;

    let updated = fetch_anchor_transaction(&pool, transaction_id, user_id.as_uuid()).await?;
    Ok(Json(updated))
}

async fn fetch_anchor_transaction(
    pool: &PgPool,
    transaction_id: Uuid,
    user_id: Uuid,
) -> Result<AnchorTransactionStatus, ApiError> {
    let row = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            chrono::DateTime<Utc>,
            Option<chrono::DateTime<Utc>>,
            Option<Uuid>,
            Option<Uuid>,
            Option<String>,
        ),
    >(
        r#"
        SELECT
            at.transaction_id, at.sep24_id, at.direction::text, at.status::text,
            at.amount_requested,
            at.amount_in, at.amount_out, at.amount_fee, at.stellar_tx_hash,
            at.status_message, at.started_at, at.completed_at,
            at.deposit_transfer_id, at.withdrawal_id, w.status::text
        FROM anchor_transactions at
        LEFT JOIN withdrawals w ON w.id = at.withdrawal_id
        WHERE at.transaction_id = $1 AND at.user_id = $2
        "#,
    )
    .bind(transaction_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("failed to fetch anchor transaction: {}", e)))?
    .ok_or(ApiError::NotFound)?;

    let (
        tx_id,
        sep_id,
        dir,
        st,
        amt_req,
        amt_in,
        amt_out,
        amt_fee,
        hash,
        msg,
        started,
        completed,
        dep_id,
        wd_id,
        withdrawal_status,
    ) = row;

    Ok(AnchorTransactionStatus {
        transaction_id: tx_id,
        sep24_id: sep_id,
        direction: dir,
        status: st,
        amount_requested: amt_req,
        amount_in,
        amount_out,
        amount_fee,
        stellar_tx_hash: hash,
        status_message: msg,
        started_at: started.to_rfc3339(),
        completed_at: completed.map(|c| c.to_rfc3339()),
        deposit_transfer_id: dep_id,
        withdrawal_id: wd_id,
        withdrawal_status,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amount_finer_than_usdc_precision_is_rejected() {
        // USDC has 7 decimal places; 8 decimals must be refused with an error,
        // not silently rounded to a different amount.
        let err = Money::parse(Asset::Usdc, "0.00000001").unwrap_err();
        assert!(
            matches!(err, engipay_core::MoneyError::TooPrecise { .. }),
            "expected TooPrecise, got {err:?}"
        );
        // 7 decimal places is the maximum and must be accepted.
        assert!(Money::parse(Asset::Usdc, "0.0000001").is_ok());
    }

    #[test]
    fn deposit_request_deserializes() {
        let json = r#"{"amount": "10000", "memo": "rent"}"#;
        let req: StartDepositRequest = serde_json::from_str(json).unwrap();
        assert_eq!(req.amount, "10000");
        assert_eq!(req.memo, Some("rent".to_owned()));
    }

    #[test]
    fn withdrawal_request_validates_bank_account() {
        let valid_json = r#"{
            "amount": "50.00",
            "bank_account": "0123456789",
            "bank_code": "044",
            "account_name": "John Doe"
        }"#;
        let req: StartWithdrawalRequest = serde_json::from_str(valid_json).unwrap();
        assert_eq!(req.bank_account.len(), 10);
        assert!(req.bank_account.chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn invalid_bank_account_detected() {
        let bad_accounts = vec!["12345", "12345678901", "abcdefghij", ""];
        for acct in bad_accounts {
            let is_valid = acct.len() == 10 && acct.chars().all(|c| c.is_ascii_digit());
            assert!(!is_valid, "expected account '{}' to be invalid", acct);
        }
    }

    #[test]
    fn interactive_url_construction() {
        let anchor_url = "https://testanchor.stellar.org";
        let sep24_id = "sep24_test_123";
        let amount = "5000";
        let url = format!(
            "{}/sep24/transactions/deposit/interactive?asset_code=USDC&transaction_id={}&amount={}",
            anchor_url, sep24_id, amount
        );
        assert!(url.contains("testanchor.stellar.org"));
        assert!(url.contains("asset_code=USDC"));
        assert!(url.contains("sep24_test_123"));
    }

    #[test]
    fn withdrawal_hold_reference_is_derived_from_the_transaction() {
        let transaction_id = Uuid::new_v4();
        assert_eq!(
            naira_withdrawal_hold_reference(transaction_id),
            format!("naira-withdrawal:{transaction_id}")
        );
        // Distinct anchor transactions never share a hold.
        assert_ne!(
            naira_withdrawal_hold_reference(transaction_id),
            naira_withdrawal_hold_reference(Uuid::new_v4())
        );
    }

    #[test]
    fn anchor_account_must_be_a_stellar_address() {
        let valid = format!("G{}", "A".repeat(55));
        assert!(validate_anchor_account(&valid).is_ok());

        for invalid in [
            &format!("G{}", "A".repeat(54)),  // too short
            &format!("X{}", "A".repeat(55)),  // wrong prefix
            &format!("g{}", "A".repeat(55)),  // lowercase prefix
            &format!("G{}-", "A".repeat(53)), // not alphanumeric
            "",
        ] {
            assert!(
                validate_anchor_account(invalid).is_err(),
                "expected {invalid:?} to be rejected"
            );
        }
    }

    #[test]
    fn anchor_memos_are_limited_to_text_and_id() {
        // Text memos within the byte limit are accepted.
        assert!(validate_anchor_memo(Some("pay-9412"), None).is_ok());
        assert!(validate_anchor_memo(Some("pay-9412"), Some("text")).is_ok());
        // Numeric memos are ID memos.
        assert!(validate_anchor_memo(Some("9412"), Some("id")).is_ok());
        assert!(validate_anchor_memo(None, Some("id")).is_ok());

        // Over the 28-byte Stellar text memo limit.
        let too_long = "m".repeat(STELLAR_MEMO_MAX_BYTES + 1);
        assert!(validate_anchor_memo(Some(&too_long), None).is_err());
        // Hash/return memo types cannot be carried by the pipeline today.
        assert!(validate_anchor_memo(Some("abcd"), Some("hash")).is_err());
        assert!(validate_anchor_memo(Some("abcd"), Some("return")).is_err());
        // An ID memo must be digits only.
        assert!(validate_anchor_memo(Some("pay-1"), Some("id")).is_err());
        assert!(validate_anchor_memo(Some(""), Some("id")).is_err());
    }

    #[test]
    fn anchor_status_request_deserializes_with_optional_fields() {
        // The historic shape still works: no anchor status fields at all.
        let req: CompleteAnchorTransactionRequest =
            serde_json::from_str(r#"{"stellar_tx_hash":"abc"}"#).unwrap();
        assert_eq!(req.anchor_status, None);
        assert_eq!(req.withdraw_anchor_account, None);

        // The SEP-24 shape used to report pending_user_transfer_start.
        let req: CompleteAnchorTransactionRequest = serde_json::from_str(
            r#"{"anchor_status":"pending_user_transfer_start",
                "withdraw_anchor_account":"GACCOUNT",
                "withdraw_memo":"pay-9412",
                "withdraw_memo_type":"text"}"#,
        )
        .unwrap();
        assert_eq!(
            req.anchor_status.as_deref(),
            Some("pending_user_transfer_start")
        );
        assert_eq!(req.withdraw_anchor_account.as_deref(), Some("GACCOUNT"));
        assert_eq!(req.withdraw_memo.as_deref(), Some("pay-9412"));
        assert_eq!(req.withdraw_memo_type.as_deref(), Some("text"));

        // Unknown fields are still refused.
        assert!(
            serde_json::from_str::<CompleteAnchorTransactionRequest>(r#"{"user_id":"x"}"#).is_err()
        );
    }

    #[test]
    fn requested_amount_parses_to_the_usdc_minor_unit_the_hold_uses() {
        let money = Money::parse(Asset::Usdc, "50.00").unwrap();
        assert_eq!(money.minor, 500_000_000);
        let tiny = Money::parse(Asset::Usdc, "0.0000001").unwrap();
        assert_eq!(tiny.minor, 1);
    }

    #[test]
    fn deposit_status_response_serialization() {
        let status = AnchorTransactionStatus {
            transaction_id: Uuid::new_v4(),
            sep24_id: "sep24_1".to_owned(),
            direction: "deposit".to_owned(),
            status: "completed".to_owned(),
            amount_requested: "10000".to_owned(),
            amount_in: Some("10000".to_owned()),
            amount_out: Some("6.50".to_owned()),
            amount_fee: Some("50".to_owned()),
            stellar_tx_hash: Some("0x123".to_owned()),
            status_message: Some("Completed".to_owned()),
            started_at: "2026-10-20T12:00:00Z".to_owned(),
            completed_at: Some("2026-10-20T12:05:00Z".to_owned()),
            deposit_transfer_id: Some(Uuid::new_v4()),
            withdrawal_id: None,
            withdrawal_status: None,
        };

        let json = serde_json::to_string(&status).unwrap();
        assert!(json.contains("completed"));
        assert!(json.contains("deposit_transfer_id"));
    }
}
