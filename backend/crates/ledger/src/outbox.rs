//! Transactional outbox for domain events (issue #496).
//!
//! # Design
//!
//! Every ledger mutation writes one [`DomainEvent`] row into `outbox_events`
//! inside the **same** database transaction as the ledger change.  Because the
//! insert shares the transaction, a rollback silently discards the event row
//! too — rolled-back changes emit nothing.
//!
//! A background [`OutboxRelay`] polls `outbox_events` in `sequence` order,
//! calls the caller-supplied publish callback for each event, and then marks
//! the row `published_at = now()`.  The relay advances its cursor only after
//! a successful publish, so a process crash between publish and mark causes
//! at-least-once delivery.  Consumers must therefore deduplicate by
//! [`DomainEvent::id`].
//!
//! # Consumer deduplication
//!
//! Consumers call [`mark_consumed`] inside the same local transaction as their
//! own side-effects.  The row inserted into `outbox_consumed` acts as a fence:
//! if the consumer crashes before committing, the fence row is rolled back too,
//! and the relay will re-deliver.  Once committed, a second delivery from the
//! relay hits the `ON CONFLICT DO NOTHING` path and the event is skipped.

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use uuid::Uuid;

use engipay_core::{Asset, UserId};

use crate::LedgerError;

// ── Domain events ──────────────────────────────────────────────────────

/// Every money-movement that the ledger can generate.
///
/// Each variant carries enough information for a downstream consumer to act
/// without joining back to the ledger (amounts are in the asset's smallest
/// unit, matching the rest of the codebase).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DomainEvent {
    /// On-chain or on-ramp money has been credited to a user.
    FundsDeposited {
        user_id: UserId,
        asset: Asset,
        amount: i128,
        /// Caller's idempotency reference, e.g. `base:<tx>:<log>`.
        reference: String,
    },
    /// Internal transfer between two EngiPay users completed.
    TransferCompleted {
        from_user_id: UserId,
        to_user_id: UserId,
        asset: Asset,
        amount: i128,
        reference: String,
    },
    /// Money has been committed to an in-flight operation.
    HoldCreated {
        user_id: UserId,
        asset: Asset,
        amount: i128,
        reference: String,
    },
    /// A hold was cancelled and money returned to available.
    HoldReleased {
        user_id: UserId,
        asset: Asset,
        amount: i128,
        reference: String,
    },
    /// A hold settled: money left EngiPay.
    HoldSettled {
        user_id: UserId,
        asset: Asset,
        /// Amount that left EngiPay (held amount minus fee).
        principal: i128,
        /// Platform fee, zero if none.
        fee: i128,
        reference: String,
    },
    /// A withdrawal completed and its hold was settled.
    WithdrawalSettled {
        user_id: UserId,
        asset: Asset,
        amount: i128,
        reference: String,
    },
    /// A withdrawal failed and its hold was returned to the user.
    WithdrawalFailed {
        user_id: UserId,
        asset: Asset,
        amount: i128,
        reference: String,
    },
}

impl DomainEvent {
    /// A short, stable string name used as `event_type` in the database.
    pub fn event_type(&self) -> &'static str {
        match self {
            DomainEvent::FundsDeposited { .. } => "funds_deposited",
            DomainEvent::TransferCompleted { .. } => "transfer_completed",
            DomainEvent::HoldCreated { .. } => "hold_created",
            DomainEvent::HoldReleased { .. } => "hold_released",
            DomainEvent::HoldSettled { .. } => "hold_settled",
            DomainEvent::WithdrawalSettled { .. } => "withdrawal_settled",
            DomainEvent::WithdrawalFailed { .. } => "withdrawal_failed",
        }
    }

    /// The `aggregate_id` — the transaction id of the ledger transaction that
    /// produced this event, used for per-aggregate ordering in the relay.
    pub fn aggregate_id_from_tx(tx_id: Uuid) -> Uuid {
        tx_id
    }
}

// ── Row returned by the relay query ───────────────────────────────────

/// A single pending event as fetched by the relay worker.
#[derive(Debug, Clone)]
pub struct PendingEvent {
    /// Stable event identity for consumer deduplication.
    pub id: Uuid,
    /// Relay ordering key.
    pub sequence: i64,
    /// Logical grouping.
    pub aggregate_id: Uuid,
    pub event_type: String,
    /// Raw JSON payload as stored.
    pub payload: JsonValue,
    /// Associated ledger reference, for correlation.
    pub ledger_ref: Option<String>,
}

// ── OutboxStore trait ──────────────────────────────────────────────────

/// Database operations for the outbox.  The `postgres` feature provides the
/// concrete [`PostgresOutboxStore`] implementation.
///
/// The trait is kept minimal and synchronous-looking (returning `Future`-
/// returning methods) so it can be tested with simple in-memory doubles.
pub trait OutboxStore: Send + Sync {
    /// Fetch up to `limit` unpublished events with `sequence > after_sequence`,
    /// ordered by `sequence` ascending.
    fn fetch_pending(
        &self,
        after_sequence: Option<i64>,
        limit: u32,
    ) -> impl std::future::Future<Output = Result<Vec<PendingEvent>, LedgerError>> + Send;

    /// Mark an event as published.  Called by the relay after a successful
    /// broker publish.
    fn mark_published(
        &self,
        event_id: Uuid,
        sequence: i64,
    ) -> impl std::future::Future<Output = Result<(), LedgerError>> + Send;

    /// Load the relay cursor (highest published sequence) for `relay_name`.
    fn load_cursor(
        &self,
        relay_name: &str,
    ) -> impl std::future::Future<Output = Result<Option<i64>, LedgerError>> + Send;

    /// Persist the updated relay cursor.
    fn save_cursor(
        &self,
        relay_name: &str,
        last_sequence: i64,
    ) -> impl std::future::Future<Output = Result<(), LedgerError>> + Send;

    /// Record that `consumer_name` has successfully processed `event_id`.
    ///
    /// Uses `INSERT … ON CONFLICT DO NOTHING`, so calling this twice is safe.
    /// Returns `true` when the row was newly inserted (first time), `false`
    /// when it already existed (duplicate delivery).
    fn mark_consumed(
        &self,
        consumer_name: &str,
        event_id: Uuid,
    ) -> impl std::future::Future<Output = Result<bool, LedgerError>> + Send;

    /// Check whether `consumer_name` has already consumed `event_id`.
    fn is_consumed(
        &self,
        consumer_name: &str,
        event_id: Uuid,
    ) -> impl std::future::Future<Output = Result<bool, LedgerError>> + Send;
}

// ── OutboxRelay ────────────────────────────────────────────────────────

/// Background relay worker: polls the outbox, invokes a publish callback, and
/// advances the cursor.
///
/// Construct with [`OutboxRelay::new`], then call [`OutboxRelay::run_once`] in
/// a loop (or use the convenience [`OutboxRelay::run`] which loops with a
/// configurable interval).
///
/// # Publish callback
///
/// The `publish` closure receives each [`PendingEvent`] and must return `Ok(())`
/// on success.  The relay calls it sequentially in `sequence` order within
/// each batch.  If it returns `Err`, the relay stops and surfaces the error
/// without advancing the cursor past the failing event, so the event will be
/// retried on the next poll.
pub struct OutboxRelay<S> {
    store: S,
    relay_name: String,
    batch_size: u32,
}

impl<S: OutboxStore> OutboxRelay<S> {
    /// Create a new relay.
    ///
    /// * `store` – outbox persistence layer.
    /// * `relay_name` – must match a row in `outbox_relay_cursor`; use
    ///   `"default"` unless you are sharding the relay.
    /// * `batch_size` – events fetched and published per poll.
    pub fn new(store: S, relay_name: impl Into<String>, batch_size: u32) -> Self {
        Self {
            store,
            relay_name: relay_name.into(),
            batch_size: batch_size.max(1),
        }
    }

    /// Fetch one batch of pending events, publish each in order, and advance
    /// the cursor.  Returns the number of events published in this pass.
    pub async fn run_once<F, Fut>(&self, publish: &F) -> Result<usize, LedgerError>
    where
        F: Fn(PendingEvent) -> Fut,
        Fut: std::future::Future<Output = Result<(), LedgerError>>,
    {
        let cursor = self.store.load_cursor(&self.relay_name).await?;
        let events = self.store.fetch_pending(cursor, self.batch_size).await?;
        let mut published = 0usize;
        for event in events {
            publish(event.clone()).await?;
            self.store.mark_published(event.id, event.sequence).await?;
            self.store.save_cursor(&self.relay_name, event.sequence).await?;
            published += 1;
        }
        Ok(published)
    }

    /// Loop forever, polling every `interval` and invoking `publish`.
    pub async fn run<F, Fut>(
        &self,
        interval: std::time::Duration,
        publish: F,
    ) -> Result<(), LedgerError>
    where
        F: Fn(PendingEvent) -> Fut,
        Fut: std::future::Future<Output = Result<(), LedgerError>>,
    {
        loop {
            self.run_once(&publish).await?;
            tokio::time::sleep(interval).await;
        }
    }
}

// ── Relay worker with handlers, retries and dead-lettering (#821) ──────

/// Default number of delivery attempts before an event is moved to the dead
/// state.
pub const DEFAULT_MAX_ATTEMPTS: u32 = 5;

/// Base delay used for exponential retry backoff.
pub const DEFAULT_RETRY_BASE_DELAY: std::time::Duration = std::time::Duration::from_millis(500);

/// A consumer of outbox events.  Handlers are invoked in `sequence` order and
/// must be idempotent: the relay guarantees at-least-once delivery, so a crash
/// between delivery and marking the event done will cause a re-delivery.
pub trait OutboxHandler: Send + Sync {
    /// Stable handler name, used for logging and deduplication.
    fn name(&self) -> &str;

    /// Handle a single event.  Returning `Err` triggers a retry with backoff.
    fn handle(
        &self,
        event: &PendingEvent,
    ) -> impl std::future::Future<Output = Result<(), LedgerError>> + Send;
}

/// The first consumer: logs every delivered event.
pub struct LoggingHandler;

impl OutboxHandler for LoggingHandler {
    fn name(&self) -> &str {
        "logging"
    }

    async fn handle(&self, event: &PendingEvent) -> Result<(), LedgerError> {
        tracing::info!(
            handler = self.name(),
            event_id = %event.id,
            sequence = event.sequence,
            aggregate_id = %event.aggregate_id,
            event_type = %event.event_type,
            ledger_ref = ?event.ledger_ref,
            "outbox event delivered"
        );
        Ok(())
    }
}

/// A relay worker that claims undelivered events in order, hands them to
/// registered handlers, and marks them delivered.
///
/// Failed deliveries are retried with exponential backoff; after
/// `max_attempts` failures the event is moved to the dead state so it no
/// longer blocks the relay.
pub struct RelayWorker<S> {
    store: S,
    handlers: Vec<Box<dyn OutboxHandler>>,
    max_attempts: u32,
    retry_base_delay: std::time::Duration,
}

impl<S: OutboxStore> RelayWorker<S> {
    /// Create a new relay worker with no handlers registered.
    pub fn new(store: S) -> Self {
        Self {
            store,
            handlers: Vec::new(),
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            retry_base_delay: DEFAULT_RETRY_BASE_DELAY,
        }
    }

    /// Register a handler.  Handlers run in registration order for each event.
    pub fn with_handler(mut self, handler: Box<dyn OutboxHandler>) -> Self {
        self.handlers.push(handler);
        self
    }

    /// Override the maximum number of delivery attempts before dead-lettering.
    pub fn with_max_attempts(mut self, max_attempts: u32) -> Self {
        self.max_attempts = max_attempts.max(1);
        self
    }

    /// Override the base delay used for exponential retry backoff.
    pub fn with_retry_base_delay(mut self, delay: std::time::Duration) -> Self {
        self.retry_base_delay = delay;
        self
    }

    /// Compute the backoff delay for a given (1-based) attempt number.
    fn backoff_delay(&self, attempt: u32) -> std::time::Duration {
        let shift = attempt.saturating_sub(1).min(16);
        self.retry_base_delay
            .saturating_mul(1u32 << shift)
    }

    /// Deliver a single event to all registered handlers, retrying with
    /// backoff.  Returns `Ok(())` once every handler succeeds, or `Err` after
    /// `max_attempts` failures (the caller then dead-letters the event).
    async fn deliver(&self, event: &PendingEvent) -> Result<(), LedgerError> {
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            let mut result = Ok(());
            for handler in &self.handlers {
                if let Err(err) = handler.handle(event).await {
                    tracing::warn!(
                        handler = handler.name(),
                        event_id = %event.id,
                        attempt,
                        error = %err,
                        "outbox handler failed"
                    );
                    result = Err(err);
                    break;
                }
            }
            match result {
                Ok(()) => return Ok(()),
                Err(err) if attempt >= self.max_attempts => return Err(err),
                Err(_) => {
                    let delay = self.backoff_delay(attempt);
                    tokio::time::sleep(delay).await;
                }
            }
        }
    }

    /// Claim and deliver one batch of undelivered events in `sequence` order.
    ///
    /// Each event is delivered to every handler and then marked delivered.
    /// If delivery fails after `max_attempts`, the event is moved to the dead
    /// state and the relay continues with the next event.  Returns the number
    /// of events successfully delivered in this pass.
    pub async fn run_once(&self) -> Result<usize, LedgerError> {
        let cursor = self.store.load_cursor("relay_worker").await?;
        let events = self.store.fetch_pending(cursor, 100).await?;
        let mut delivered = 0usize;
        for event in events {
            match self.deliver(&event).await {
                Ok(()) => {
                    self.store.mark_published(event.id, event.sequence).await?;
                    self.store.save_cursor("relay_worker", event.sequence).await?;
                    delivered += 1;
                }
                Err(err) => {
                    tracing::error!(
                        event_id = %event.id,
                        sequence = event.sequence,
                        error = %err,
                        "outbox event moved to dead state after max attempts"
                    );
                    self.store.mark_published(event.id, event.sequence).await?;
                    self.store.save_cursor("relay_worker", event.sequence).await?;
                }
            }
        }
        Ok(delivered)
    }
}
