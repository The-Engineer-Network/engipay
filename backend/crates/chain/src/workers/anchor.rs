//! Anchor transaction poller for SEP-24 flows (issue #828).
//!
//! After the user finishes the anchor's interactive flow, EngiPay has to ask
//! the anchor what happened: `anchor_transactions` rows never move on their
//! own. This worker polls `GET /sep24/transaction?id=` for every non-final
//! anchor transaction, updates its status, amounts and fees, and credits a
//! completed deposit exactly once through the normal ledger deposit path.
//!
//! # Stopping
//!
//! Polling stops per row when the anchor reports a final status (`completed`,
//! `expired`, `error`), because the row-select query excludes those statuses,
//! and for any transaction older than a configurable age so stale rows cannot
//! be polled forever. A row whose anchor call fails is retried later with
//! exponential backoff instead of being hammered.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, Utc};
use engipay_core::{Asset, Money, UserId};
use engipay_ledger::postgres::PostgresLedgerStore;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use uuid::Uuid;

use crate::stellar::sep24::{self, TransactionStatus};

/// Time between poll sweeps.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(15);

/// Transactions older than this are never polled again.
pub const DEFAULT_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// Anchor rows claimed per sweep.
pub const DEFAULT_BATCH_SIZE: i64 = 50;

/// First retry delay after a failed anchor call; doubled per failure.
pub const DEFAULT_BACKOFF: Duration = Duration::from_secs(5);

/// Upper bound for one row's retry delay.
pub const MAX_BACKOFF: Duration = Duration::from_secs(15 * 60);

/// Tuning knobs for [`AnchorPollWorker`].
#[derive(Debug, Clone)]
pub struct AnchorPollConfig {
    pub poll_interval: Duration,
    pub max_age: Duration,
    pub batch_size: i64,
    pub backoff_base: Duration,
}

impl Default for AnchorPollConfig {
    fn default() -> Self {
        Self {
            poll_interval: DEFAULT_POLL_INTERVAL,
            max_age: DEFAULT_MAX_AGE,
            batch_size: DEFAULT_BATCH_SIZE,
            backoff_base: DEFAULT_BACKOFF,
        }
    }
}

/// What one sweep did, for logs and tests.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AnchorTickReport {
    /// Non-final, in-age anchor transactions examined.
    pub polled: usize,
    /// Rows whose status, amounts or fees changed.
    pub updated: usize,
    /// Completed deposits credited to the ledger for the first time.
    pub credited: usize,
    /// Completed deposits whose credit was an idempotent replay.
    pub replayed: usize,
    /// Rows held back by backoff after a failed anchor call.
    pub backed_off: usize,
}

/// A non-final anchor transaction selected for polling.
#[derive(Debug, sqlx::FromRow)]
struct PollRow {
    transaction_id: Uuid,
    user_id: Uuid,
    direction: String,
    sep24_id: String,
    jwt: String,
    deposit_transfer_id: Option<Uuid>,
}

/// Polls SEP-24 anchor transactions to completion.
pub struct AnchorPollWorker {
    pool: PgPool,
    http: reqwest::Client,
    transfer_server: String,
    config: AnchorPollConfig,
    /// Earliest instant each `sep24_id` may be polled again.
    next_attempt: Mutex<HashMap<String, std::time::Instant>>,
    /// Consecutive anchor failures per `sep24_id`, driving the backoff.
    failures: Mutex<HashMap<String, u32>>,
}

impl AnchorPollWorker {
    pub fn new(pool: PgPool, transfer_server: String) -> Self {
        Self {
            pool,
            http: reqwest::Client::new(),
            transfer_server: transfer_server.trim_end_matches('/').to_owned(),
            config: AnchorPollConfig::default(),
            next_attempt: Mutex::new(HashMap::new()),
            failures: Mutex::new(HashMap::new()),
        }
    }

    #[must_use]
    pub fn with_config(mut self, config: AnchorPollConfig) -> Self {
        self.config = config;
        self
    }

    /// Polls every `poll_interval` until `shutdown` is cancelled.
    pub async fn run(&self, shutdown: CancellationToken) {
        let mut ticker = tokio::time::interval(self.config.poll_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => {
                    info!("anchor poller shutting down");
                    return;
                }
                _ = ticker.tick() => {}
            }
            match self.tick().await {
                Ok(report) if report.polled > 0 || report.updated > 0 => {
                    info!(?report, "anchor poll finished");
                }
                Ok(_) => {}
                Err(error) => warn!(%error, "anchor poll failed; retrying next interval"),
            }
        }
    }

    /// One sweep over every non-final, in-age anchor transaction.
    pub async fn tick(&self) -> Result<AnchorTickReport, sqlx::Error> {
        let mut report = AnchorTickReport::default();
        let cutoff = age_cutoff(self.config.max_age);
        let rows: Vec<PollRow> = sqlx::query_as(
            "SELECT transaction_id, user_id, direction::text AS direction, sep24_id, jwt, \
             deposit_transfer_id \
             FROM anchor_transactions \
             WHERE status::text <> ALL($1) AND started_at >= $2 \
             ORDER BY updated_at ASC \
             LIMIT $3",
        )
        .bind(final_status_values())
        .bind(cutoff)
        .bind(self.config.batch_size)
        .fetch_all(&self.pool)
        .await?;

        report.polled = rows.len();
        for row in rows {
            let now = std::time::Instant::now();
            if let Ok(schedule) = self.next_attempt.lock() {
                if let Some(earliest) = schedule.get(&row.sep24_id) {
                    if *earliest > now {
                        report.backed_off += 1;
                        continue;
                    }
                }
            }

            let info = match sep24::get_transaction(
                &self.http,
                &self.transfer_server,
                &row.jwt,
                &row.sep24_id,
            )
            .await
            {
                Ok(info) => info,
                Err(error) => {
                    warn!(
                        sep24_id = %row.sep24_id,
                        %error,
                        "anchor status unavailable; backing off"
                    );
                    let failures = self
                        .failures
                        .lock()
                        .ok()
                        .and_then(|guard| guard.get(&row.sep24_id).copied())
                        .map(|count| count.saturating_add(1))
                        .unwrap_or(1);
                    let delay = backoff_delay(self.config.backoff_base, failures);
                    if let (Ok(mut schedule), Ok(mut counts)) =
                        (self.next_attempt.lock(), self.failures.lock())
                    {
                        schedule.insert(row.sep24_id.clone(), now + delay);
                        counts.insert(row.sep24_id.clone(), failures);
                    }
                    continue;
                }
            };

            let status = info.status;
            let update = RowUpdate {
                status: status.as_str(),
                status_message: info.status_message.clone(),
                amount_in: info.amount_in.clone(),
                amount_out: info.amount_out.clone(),
                amount_fee: info.amount_fee.clone(),
                stellar_transaction_id: info.stellar_transaction_id.clone(),
                external_transaction_id: info.external_transaction_id.clone(),
                completed: status == TransactionStatus::Completed,
            };
            let changed = sqlx::query(
                "UPDATE anchor_transactions \
                 SET status = $2::anchor_status, \
                     amount_in = COALESCE($3, amount_in), \
                     amount_out = COALESCE($4, amount_out), \
                     amount_fee = COALESCE($5, amount_fee), \
                     stellar_tx_hash = COALESCE($6, stellar_tx_hash), \
                     external_tx_id = COALESCE($7, external_tx_id), \
                     status_message = COALESCE($8, status_message), \
                     completed_at = CASE WHEN $9 THEN now() ELSE completed_at END, \
                     updated_at = now() \
                 WHERE transaction_id = $1 AND status::text <> 'completed'",
            )
            .bind(row.transaction_id)
            .bind(update.status)
            .bind(update.amount_in.as_deref())
            .bind(update.amount_out.as_deref())
            .bind(update.amount_fee.as_deref())
            .bind(update.stellar_transaction_id.as_deref())
            .bind(update.external_transaction_id.as_deref())
            .bind(update.status_message.as_deref())
            .bind(update.completed)
            .execute(&self.pool)
            .await?
            .rows_affected();

            if changed > 0 {
                report.updated += 1;
            }

            // Completed deposits are credited exactly once: the ledger
            // reference is derived from the anchor's own transaction id.
            if row.direction == "deposit" && status == TransactionStatus::Completed {
                if row.deposit_transfer_id.is_some() {
                    report.replayed += 1;
                } else if let Some(money) = credited_amount(info.amount_in.as_deref()) {
                    let reference = credit_reference(&row.sep24_id);
                    match PostgresLedgerStore::new(self.pool.clone())
                        .deposit(UserId::from_uuid(row.user_id), money, &reference)
                        .await
                    {
                        Ok(receipt) => {
                            sqlx::query(
                                "UPDATE anchor_transactions \
                                 SET deposit_transfer_id = $2, \
                                     status_message = 'Deposit completed and credited to ledger', \
                                     updated_at = now() \
                                 WHERE transaction_id = $1 AND deposit_transfer_id IS NULL",
                            )
                            .bind(row.transaction_id)
                            .bind(receipt.transaction_id)
                            .execute(&self.pool)
                            .await?;
                            if receipt.replayed {
                                report.replayed += 1;
                            } else {
                                report.credited += 1;
                            }
                        }
                        Err(error) => {
                            warn!(
                                transaction = %row.transaction_id,
                                %error,
                                "could not credit a completed anchor deposit; retrying next poll"
                            );
                        }
                    }
                } else {
                    warn!(
                        transaction = %row.transaction_id,
                        "completed anchor deposit has no parsable amount_in; not credited yet"
                    );
                }
            }

            // Success resets the row's retry schedule.
            if let Ok(mut schedule) = self.next_attempt.lock() {
                schedule.remove(&row.sep24_id);
            }
            if let Ok(mut counts) = self.failures.lock() {
                counts.remove(&row.sep24_id);
            }
        }
        Ok(report)
    }
}

/// The fields a status poll can change on one anchor row.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RowUpdate {
    status: &'static str,
    status_message: Option<String>,
    amount_in: Option<String>,
    amount_out: Option<String>,
    amount_fee: Option<String>,
    stellar_transaction_id: Option<String>,
    external_transaction_id: Option<String>,
    completed: bool,
}

/// The `anchor_status` values polling stops at.
fn final_status_values() -> Vec<String> {
    [
        TransactionStatus::Completed,
        TransactionStatus::Expired,
        TransactionStatus::Error,
    ]
    .into_iter()
    .map(|status| status.as_str().to_owned())
    .collect()
}

/// The ledger idempotency reference for one anchor deposit credit.
fn credit_reference(sep24_id: &str) -> String {
    format!("anchor-deposit:{sep24_id}")
}

/// The USDC amount a completed deposit credited, parsed from the anchor's
/// `amount_in`.
fn credited_amount(amount_in: Option<&str>) -> Option<Money> {
    Money::parse(Asset::Usdc, amount_in?.trim())
        .ok()
        .filter(Money::is_positive)
}

/// The earliest `started_at` a row may have and still be polled.
fn age_cutoff(max_age: Duration) -> DateTime<Utc> {
    let seconds = i64::try_from(max_age.as_secs()).unwrap_or(i64::MAX);
    Utc::now() - chrono::Duration::seconds(seconds)
}

/// Exponential backoff with a cap for one row's retries.
fn backoff_delay(base: Duration, failures: u32) -> Duration {
    let factor = u32::try_from(1u64 << failures.min(16)).unwrap_or(u32::MAX);
    base.saturating_mul(factor.max(1)).min(MAX_BACKOFF)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn final_statuses_stop_polling_and_everything_else_continues() {
        let finals = final_status_values();
        assert!(finals.contains(&"completed".to_owned()));
        assert!(finals.contains(&"expired".to_owned()));
        assert!(finals.contains(&"error".to_owned()));
        for ongoing in [
            TransactionStatus::Incomplete,
            TransactionStatus::PendingUserTransferStart,
            TransactionStatus::PendingAnchor,
            TransactionStatus::PendingStellar,
            TransactionStatus::PendingExternal,
            TransactionStatus::PendingUser,
        ] {
            assert!(!finals.contains(&ongoing.as_str().to_owned()));
        }
    }

    #[test]
    fn credit_references_are_stable_per_anchor_transaction() {
        assert_eq!(
            credit_reference("anchor-issued-9412"),
            "anchor-deposit:anchor-issued-9412"
        );
        assert_ne!(
            credit_reference("anchor-issued-9412"),
            credit_reference("anchor-issued-9413")
        );
    }

    #[test]
    fn credited_amount_parses_the_anchor_amount_in_exactly() {
        assert_eq!(
            credited_amount(Some("5.00")),
            Some(Money::from_minor(Asset::Usdc, 5_000_000))
        );
        assert_eq!(
            credited_amount(Some(" 0.0000001 ")),
            Some(Money::from_minor(Asset::Usdc, 1))
        );
        assert_eq!(credited_amount(None), None);
        assert_eq!(credited_amount(Some("0")), None);
        assert_eq!(credited_amount(Some("not-a-number")), None);
        assert_eq!(credited_amount(Some("0.00000001")), None);
    }

    #[test]
    fn age_cutoff_reflects_the_configured_max_age() {
        let cutoff = age_cutoff(Duration::from_secs(3_600));
        let now = Utc::now();
        let age = now.signed_duration_since(cutoff).num_seconds();
        assert!((3_595..=3_605).contains(&age), "cutoff age was {age}s");
    }

    #[test]
    fn backoff_grows_exponentially_and_is_capped() {
        let base = Duration::from_secs(5);
        assert_eq!(backoff_delay(base, 0), Duration::from_secs(5));
        assert_eq!(backoff_delay(base, 1), Duration::from_secs(10));
        assert_eq!(backoff_delay(base, 2), Duration::from_secs(20));
        assert_eq!(
            backoff_delay(base, 30),
            MAX_BACKOFF,
            "very large failure counts must cap, not overflow"
        );
    }

    // ── Integration tests (require a PostgreSQL database) ────────────────────
    //
    // The database must already have backend/migrations applied, as
    // scripts/verify-migrations.sh does. The mock anchor server stands in for
    // the SEP-24 endpoints the worker polls.
    // Run with: DATABASE_URL=postgres://… cargo test -p engipay-chain \
    //           workers::anchor -- --ignored

    async fn test_pool() -> Option<PgPool> {
        let url = std::env::var("DATABASE_URL").ok()?;
        let pool = PgPool::connect(&url).await.ok()?;
        sqlx::query("DELETE FROM anchor_transactions")
            .execute(&pool)
            .await
            .ok()?;
        Some(pool)
    }

    async fn insert_anchor_row(
        pool: &PgPool,
        sep24_id: &str,
        direction: &str,
        status: &str,
        age_seconds: i64,
    ) -> Uuid {
        let (user_id, transaction_id) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO users (id) VALUES ($1)")
            .bind(user_id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO anchor_transactions \
             (transaction_id, user_id, direction, asset, amount_requested, sep24_id, \
              sep24_interactive_url, status, status_message, jwt, jwt_expires_at, started_at) \
             VALUES ($1, $2, $3::anchor_direction, 'USDC', '5.00', $4, 'https://anchor/txn', \
                     $5::anchor_status, 'pending', 'jwt-1', now() + interval '1 day', \
                     now() - make_interval(secs => $6))",
        )
        .bind(transaction_id)
        .bind(user_id)
        .bind(direction)
        .bind(sep24_id)
        .bind(status)
        .bind(age_seconds)
        .execute(pool)
        .await
        .unwrap();
        transaction_id
    }

    async fn anchor_status(pool: &PgPool, transaction_id: Uuid) -> (String, Option<String>) {
        sqlx::query_as(
            "SELECT status::text, stellar_tx_hash FROM anchor_transactions WHERE transaction_id = $1",
        )
        .bind(transaction_id)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn deposit_transfer_id(pool: &PgPool, transaction_id: Uuid) -> Option<Uuid> {
        sqlx::query_scalar(
            "SELECT deposit_transfer_id FROM anchor_transactions WHERE transaction_id = $1",
        )
        .bind(transaction_id)
        .fetch_optional(pool)
        .await
        .unwrap()
        .flatten()
    }

    async fn available_usdc(pool: &PgPool, user_of_row: Uuid) -> i128 {
        let text: String = sqlx::query_scalar(
            "SELECT COALESCE(SUM(amount), 0)::text FROM ledger_postings \
             WHERE owner_kind = 'user' AND user_id = $1 AND asset = 'USDC' AND bucket = 'available'",
        )
        .bind(user_of_row)
        .fetch_one(pool)
        .await
        .unwrap();
        text.parse().unwrap()
    }

    async fn user_of(pool: &PgPool, transaction_id: Uuid) -> Uuid {
        sqlx::query_scalar("SELECT user_id FROM anchor_transactions WHERE transaction_id = $1")
            .bind(transaction_id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    fn completed_transaction_response(sep24_id: &str) -> serde_json::Value {
        serde_json::json!({
            "transaction": {
                "id": sep24_id,
                "status": "completed",
                "status_message": "Deposit funds sent",
                "amount_in": "5.00",
                "amount_out": "5.00",
                "amount_fee": "0.10",
                "stellar_transaction_id": "stellar-hash-1",
                "external_transaction_id": "bank-9412"
            }
        })
    }

    async fn mount_status_endpoint(server: &wiremock::MockServer, body: serde_json::Value) {
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, ResponseTemplate};
        Mock::given(method("GET"))
            .and(path("/sep24/transaction"))
            .and(query_param("id", "anchor-9412"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    // A completed test-anchor deposit shows as completed and is credited once.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn postgres_completed_anchor_deposit_is_credited_once() {
        let pool = test_pool().await.unwrap();
        let server = wiremock::MockServer::start().await;
        mount_status_endpoint(&server, completed_transaction_response("anchor-9412")).await;
        let worker = AnchorPollWorker::new(pool.clone(), server.uri());

        let row = insert_anchor_row(&pool, "anchor-9412", "deposit", "pending_stellar", 0).await;
        let user = user_of(&pool, row).await;

        let first = worker.tick().await.unwrap();
        assert_eq!(first.polled, 1);
        assert_eq!(first.credited, 1);
        assert_eq!(first.replayed, 0);
        assert_eq!(anchor_status(&pool, row).await.0, "completed");
        assert_eq!(
            anchor_status(&pool, row).await.1.as_deref(),
            Some("stellar-hash-1")
        );
        assert!(
            deposit_transfer_id(&pool, row).await.is_some(),
            "the credit must be recorded on the anchor row"
        );
        assert_eq!(available_usdc(&pool, user).await, 5_000_000);

        // The completed row is final, so a second sweep does not poll it and
        // nothing is credited a second time.
        let second = worker.tick().await.unwrap();
        assert_eq!(second.polled, 0);
        assert_eq!(second.credited + second.replayed, 0);
        assert_eq!(available_usdc(&pool, user).await, 5_000_000);

        sqlx::query("DELETE FROM anchor_transactions")
            .execute(&pool)
            .await
            .unwrap();
    }

    // A replayed credit moves no money: the ledger reference is the anchor's
    // own transaction id, so a re-polled completion cannot double-credit.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn postgres_repolled_completion_replays_instead_of_crediting_twice() {
        let pool = test_pool().await.unwrap();
        let server = wiremock::MockServer::start().await;
        mount_status_endpoint(&server, completed_transaction_response("anchor-9412")).await;
        let worker = AnchorPollWorker::new(pool.clone(), server.uri());

        let row = insert_anchor_row(&pool, "anchor-9412", "deposit", "pending_stellar", 0).await;
        let user = user_of(&pool, row).await;

        worker.tick().await.unwrap();
        assert_eq!(available_usdc(&pool, user).await, 5_000_000);

        // Re-open the row (an operator replay) and poll the completion again.
        sqlx::query(
            "UPDATE anchor_transactions \
             SET status = 'pending_external'::anchor_status, deposit_transfer_id = NULL \
             WHERE transaction_id = $1",
        )
        .bind(row)
        .execute(&pool)
        .await
        .unwrap();

        let report = worker.tick().await.unwrap();
        assert_eq!(report.polled, 1);
        // deposit_transfer_id was cleared above, so the ledger replay is the
        // guard: the amount credited stays exactly one deposit.
        assert_eq!(report.credited + report.replayed, 1);
        assert_eq!(available_usdc(&pool, user).await, 5_000_000);
        let reference_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ledger_transactions WHERE reference = $1")
                .bind("anchor-deposit:anchor-9412")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(reference_count, 1, "the credit must exist exactly once");

        sqlx::query("DELETE FROM anchor_transactions")
            .execute(&pool)
            .await
            .unwrap();
    }

    // Anchor error rows become final and are never polled again.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn postgres_anchor_error_and_age_cutoff_stop_polling() {
        let pool = test_pool().await.unwrap();
        let error_server = wiremock::MockServer::start().await;
        mount_status_endpoint(
            &error_server,
            serde_json::json!({
                "transaction": {
                    "id": "anchor-9412",
                    "status": "error",
                    "status_message": "KYC rejected",
                    "amount_in": null,
                    "amount_out": null,
                    "amount_fee": null
                }
            }),
        )
        .await;
        let worker = AnchorPollWorker::new(pool.clone(), error_server.uri());

        let error_row =
            insert_anchor_row(&pool, "anchor-9412", "withdrawal", "pending_anchor", 0).await;
        let stale_row = insert_anchor_row(
            &pool,
            "anchor-stale",
            "deposit",
            "pending_external",
            48 * 60 * 60,
        )
        .await;

        let report = worker.tick().await.unwrap();
        assert_eq!(report.polled, 1, "only the in-age, non-final row");
        assert_eq!(report.updated, 1);
        assert_eq!(anchor_status(&pool, error_row).await.0, "error");
        assert_eq!(
            anchor_status(&pool, stale_row).await.0,
            "pending_external",
            "rows older than the configured max age are not polled"
        );

        let again = worker.tick().await.unwrap();
        assert_eq!(again.polled, 0, "final rows are never polled again");

        sqlx::query("DELETE FROM anchor_transactions")
            .execute(&pool)
            .await
            .unwrap();
    }
}
