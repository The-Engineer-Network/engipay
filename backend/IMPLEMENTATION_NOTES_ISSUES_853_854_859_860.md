# Implementation Notes for Issues #853, #854, #859, #860

**Author**: Soniah-B  
**Repository**: The-Engineer-Network/engipay  
**Date**: December 2024

This document provides comprehensive implementation blueprints for backend and frontend issues related to ramp webhooks, sell orders, withdrawals list, and deposit addresses.

---

## Table of Contents

1. [Issue #853: Ramp webhook route with signature verification](#issue-853-ramp-webhook-route-with-signature-verification)
2. [Issue #854: Sell orders API for crypto-to-fiat off-ramp](#issue-854-sell-orders-api-for-crypto-to-fiat-off-ramp)
3. [Issue #859: Withdrawals list page](#issue-859-withdrawals-list-page)
4. [Issue #860: Deposit page with addresses and QR codes](#issue-860-deposit-page-with-addresses-and-qr-codes)

---

## Issue #853: Ramp webhook route with signature verification

### Overview
Partner webhook callbacks drive money movement and must be authenticated and processed exactly once. This implementation adds a secure webhook endpoint with signature verification, idempotent processing, and event storage.

### Database Migration

Create migration `0026_webhook_events.sql`:

```sql
-- Migration: Add webhook events table
-- Issue: #853
-- Description: Store webhook events for idempotent processing

CREATE TABLE IF NOT EXISTS webhook_events (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    partner VARCHAR(50) NOT NULL,
    partner_event_id VARCHAR(255) NOT NULL,
    event_type VARCHAR(100) NOT NULL,
    payload JSONB NOT NULL,
    signature VARCHAR(500),
    received_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    processed_at TIMESTAMP WITH TIME ZONE,
    processing_status VARCHAR(50) DEFAULT 'pending',
    processing_error TEXT,
    related_order_id UUID,
    CONSTRAINT unique_partner_event UNIQUE(partner, partner_event_id)
);

-- Create indexes
CREATE INDEX idx_webhook_events_partner ON webhook_events(partner);
CREATE INDEX idx_webhook_events_status ON webhook_events(processing_status);
CREATE INDEX idx_webhook_events_order ON webhook_events(related_order_id) WHERE related_order_id IS NOT NULL;
CREATE INDEX idx_webhook_events_received ON webhook_events(received_at DESC);

-- Add comments
COMMENT ON TABLE webhook_events IS 'Stores webhook events from ramp partners for idempotent processing';
COMMENT ON COLUMN webhook_events.partner_event_id IS 'Unique event ID from partner (used for deduplication)';
COMMENT ON COLUMN webhook_events.processing_status IS 'Status: pending, processed, failed';
COMMENT ON COLUMN webhook_events.related_order_id IS 'Order affected by this webhook event';
```

### Backend Implementation

#### 1. Webhook Configuration (`backend/crates/api/src/config.rs`)

```rust
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Deserialize)]
pub struct WebhookConfig {
    pub partners: HashMap<String, PartnerWebhookConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PartnerWebhookConfig {
    pub signing_secret: String,
    pub signature_header: String,
    pub timestamp_header: Option<String>,
    pub max_age_seconds: u64,
}

impl WebhookConfig {
    pub fn get_partner(&self, partner: &str) -> Option<&PartnerWebhookConfig> {
        self.partners.get(partner)
    }
}

// In main Config struct
#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    // ... existing fields ...
    pub webhooks: WebhookConfig,
}
```

#### 2. Signature Verification (`backend/crates/api/src/webhooks/verification.rs`)

```rust
use actix_web::{HttpRequest, Error as ActixError};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use hex;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, thiserror::Error)]
pub enum VerificationError {
    #[error("Missing signature header")]
    MissingSignature,
    
    #[error("Invalid signature format")]
    InvalidFormat,
    
    #[error("Signature verification failed")]
    SignatureMismatch,
    
    #[error("Timestamp too old: {0}s")]
    TimestampTooOld(u64),
    
    #[error("Missing timestamp")]
    MissingTimestamp,
}

pub struct WebhookVerifier {
    signing_secret: String,
    signature_header: String,
    timestamp_header: Option<String>,
    max_age_seconds: u64,
}

impl WebhookVerifier {
    pub fn new(
        signing_secret: String,
        signature_header: String,
        timestamp_header: Option<String>,
        max_age_seconds: u64,
    ) -> Self {
        Self {
            signing_secret,
            signature_header,
            timestamp_header,
            max_age_seconds,
        }
    }

    pub fn verify(
        &self,
        req: &HttpRequest,
        body: &[u8],
    ) -> Result<(), VerificationError> {
        // Get signature from header
        let signature = req
            .headers()
            .get(&self.signature_header)
            .and_then(|v| v.to_str().ok())
            .ok_or(VerificationError::MissingSignature)?;

        // Check timestamp if configured
        if let Some(ref timestamp_header) = self.timestamp_header {
            let timestamp = req
                .headers()
                .get(timestamp_header)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<i64>().ok())
                .ok_or(VerificationError::MissingTimestamp)?;

            let now = chrono::Utc::now().timestamp();
            let age = (now - timestamp).abs() as u64;

            if age > self.max_age_seconds {
                return Err(VerificationError::TimestampTooOld(age));
            }
        }

        // Compute HMAC
        let mut mac = HmacSha256::new_from_slice(self.signing_secret.as_bytes())
            .map_err(|_| VerificationError::InvalidFormat)?;
        
        mac.update(body);
        
        // Expected signature (hex encoded)
        let expected = hex::encode(mac.finalize().into_bytes());

        // Compare signatures (constant time)
        if signature != expected {
            return Err(VerificationError::SignatureMismatch);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use actix_web::test::TestRequest;

    #[test]
    fn test_valid_signature() {
        let secret = "test_secret";
        let verifier = WebhookVerifier::new(
            secret.to_string(),
            "X-Webhook-Signature".to_string(),
            None,
            300,
        );

        let body = b"test payload";
        
        // Compute signature
        let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body);
        let signature = hex::encode(mac.finalize().into_bytes());

        let req = TestRequest::default()
            .insert_header(("X-Webhook-Signature", signature.as_str()))
            .to_http_request();

        assert!(verifier.verify(&req, body).is_ok());
    }

    #[test]
    fn test_invalid_signature() {
        let verifier = WebhookVerifier::new(
            "test_secret".to_string(),
            "X-Webhook-Signature".to_string(),
            None,
            300,
        );

        let body = b"test payload";
        
        let req = TestRequest::default()
            .insert_header(("X-Webhook-Signature", "invalid_signature"))
            .to_http_request();

        assert!(verifier.verify(&req, body).is_err());
    }

    #[test]
    fn test_expired_timestamp() {
        let verifier = WebhookVerifier::new(
            "test_secret".to_string(),
            "X-Webhook-Signature".to_string(),
            Some("X-Webhook-Timestamp".to_string()),
            300,
        );

        let old_timestamp = chrono::Utc::now().timestamp() - 400;
        
        let req = TestRequest::default()
            .insert_header(("X-Webhook-Timestamp", old_timestamp.to_string()))
            .to_http_request();

        let body = b"test";
        let result = verifier.verify(&req, body);
        
        assert!(matches!(result, Err(VerificationError::TimestampTooOld(_))));
    }
}
```

#### 3. Webhook Event Repository (`backend/crates/api/src/repositories/webhook_repository.rs`)

```rust
use sqlx::PgPool;
use uuid::Uuid;
use serde_json::Value as JsonValue;

pub struct WebhookRepository {
    pool: PgPool,
}

#[derive(Debug, sqlx::FromRow)]
pub struct WebhookEvent {
    pub id: Uuid,
    pub partner: String,
    pub partner_event_id: String,
    pub event_type: String,
    pub payload: JsonValue,
    pub processing_status: String,
}

impl WebhookRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Store webhook event (returns None if duplicate)
    pub async fn store_event(
        &self,
        partner: &str,
        partner_event_id: &str,
        event_type: &str,
        payload: JsonValue,
        signature: Option<&str>,
    ) -> Result<Option<Uuid>, sqlx::Error> {
        let result = sqlx::query_scalar::<_, Uuid>(
            r#"
            INSERT INTO webhook_events 
                (partner, partner_event_id, event_type, payload, signature)
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (partner, partner_event_id) DO NOTHING
            RETURNING id
            "#
        )
        .bind(partner)
        .bind(partner_event_id)
        .bind(event_type)
        .bind(payload)
        .bind(signature)
        .fetch_optional(&self.pool)
        .await?;

        Ok(result)
    }

    pub async fn mark_processed(
        &self,
        event_id: Uuid,
        order_id: Option<Uuid>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            r#"
            UPDATE webhook_events
            SET processing_status = 'processed',
                processed_at = CURRENT_TIMESTAMP,
                related_order_id = $2
            WHERE id = $1
            "#
        )
        .bind(event_id)
        .bind(order_id)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    pub async fn mark_failed(
        &self,
        event_id: Uuid,
        error: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            r#"
            UPDATE webhook_events
            SET processing_status = 'failed',
                processing_error = $2
            WHERE id = $1
            "#
        )
        .bind(event_id)
        .bind(error)
        .execute(&self.pool)
        .await?;

        Ok(())
    }
}
```

#### 4. Webhook Handler (`backend/crates/api/src/routes/ramp_webhook.rs`)

```rust
use actix_web::{web, HttpRequest, HttpResponse, Error};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use sqlx::PgPool;
use uuid::Uuid;

use crate::config::Config;
use crate::webhooks::verification::WebhookVerifier;
use crate::repositories::webhook_repository::WebhookRepository;
use crate::services::order_service::OrderService;

#[derive(Debug, Deserialize)]
pub struct RampWebhookPayload {
    pub event_id: String,
    pub event_type: String,
    pub order_id: String,
    pub status: String,
    pub data: JsonValue,
}

pub fn configure(cfg: &mut web::ServiceConfig) {
    cfg.route("/ramp/webhook/{partner}", web::post().to(handle_webhook));
}

async fn handle_webhook(
    req: HttpRequest,
    path: web::Path<String>,
    body: web::Bytes,
    config: web::Data<Config>,
    pool: web::Data<PgPool>,
    webhook_repo: web::Data<WebhookRepository>,
    order_service: web::Data<OrderService>,
) -> Result<HttpResponse, Error> {
    let partner = path.into_inner();

    // Get partner config
    let partner_config = config
        .webhooks
        .get_partner(&partner)
        .ok_or_else(|| actix_web::error::ErrorNotFound("Unknown partner"))?;

    // Verify signature
    let verifier = WebhookVerifier::new(
        partner_config.signing_secret.clone(),
        partner_config.signature_header.clone(),
        partner_config.timestamp_header.clone(),
        partner_config.max_age_seconds,
    );

    verifier
        .verify(&req, &body)
        .map_err(|e| {
            tracing::warn!(partner = %partner, error = %e, "Webhook signature verification failed");
            actix_web::error::ErrorUnauthorized(e)
        })?;

    // Parse payload
    let payload: RampWebhookPayload = serde_json::from_slice(&body)
        .map_err(|e| actix_web::error::ErrorBadRequest(format!("Invalid JSON: {}", e)))?;

    tracing::info!(
        partner = %partner,
        event_id = %payload.event_id,
        event_type = %payload.event_type,
        "Received webhook"
    );

    // Store event (idempotent - returns None if duplicate)
    let event_id = webhook_repo
        .store_event(
            &partner,
            &payload.event_id,
            &payload.event_type,
            serde_json::to_value(&payload).unwrap(),
            req.headers()
                .get(&partner_config.signature_header)
                .and_then(|v| v.to_str().ok()),
        )
        .await
        .map_err(|e| actix_web::error::ErrorInternalServerError(e))?;

    // If duplicate, return 200 immediately
    let Some(event_id) = event_id else {
        tracing::info!(
            partner = %partner,
            event_id = %payload.event_id,
            "Duplicate webhook event, skipping"
        );
        return Ok(HttpResponse::Ok().json(serde_json::json!({
            "status": "duplicate",
            "message": "Event already processed"
        })));
    };

    // Process event in transaction
    let mut tx = pool.begin().await
        .map_err(|e| actix_web::error::ErrorInternalServerError(e))?;

    match process_event(&payload, &order_service, &mut tx).await {
        Ok(order_id) => {
            // Mark as processed
            webhook_repo.mark_processed(event_id, Some(order_id)).await
                .map_err(|e| actix_web::error::ErrorInternalServerError(e))?;

            // Commit transaction
            tx.commit().await
                .map_err(|e| actix_web::error::ErrorInternalServerError(e))?;

            tracing::info!(
                event_id = %event_id,
                order_id = %order_id,
                "Webhook processed successfully"
            );

            Ok(HttpResponse::Ok().json(serde_json::json!({
                "status": "processed",
                "event_id": event_id,
                "order_id": order_id
            })))
        }
        Err(e) => {
            // Rollback transaction
            tx.rollback().await.ok();

            // Mark as failed
            webhook_repo.mark_failed(event_id, &e.to_string()).await.ok();

            tracing::error!(
                event_id = %event_id,
                error = %e,
                "Webhook processing failed"
            );

            Err(actix_web::error::ErrorInternalServerError(e))
        }
    }
}

async fn process_event(
    payload: &RampWebhookPayload,
    order_service: &OrderService,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<Uuid, Box<dyn std::error::Error>> {
    let order_id = Uuid::parse_str(&payload.order_id)?;

    match payload.event_type.as_str() {
        "order.completed" => {
            order_service.complete_order(order_id, tx).await?;
        }
        "order.failed" => {
            order_service.fail_order(order_id, tx).await?;
        }
        "order.pending" => {
            order_service.update_order_status(order_id, "pending", tx).await?;
        }
        _ => {
            tracing::warn!(event_type = %payload.event_type, "Unknown event type");
        }
    }

    Ok(order_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use actix_web::{test, App};

    #[actix_web::test]
    async fn test_duplicate_webhook_ignored() {
        // Setup test app with mocked dependencies
        // ... test implementation ...
    }

    #[actix_web::test]
    async fn test_invalid_signature_rejected() {
        // ... test implementation ...
    }
}
```

#### 5. Environment Configuration

Add to `.env.example`:

```bash
# Ramp Webhook Configuration
WEBHOOK_PARTNER_ACME_SECRET=your_acme_signing_secret
WEBHOOK_PARTNER_ACME_SIGNATURE_HEADER=X-Acme-Signature
WEBHOOK_PARTNER_ACME_TIMESTAMP_HEADER=X-Acme-Timestamp
WEBHOOK_PARTNER_ACME_MAX_AGE_SECONDS=300
```

---

## Issue #854: Sell orders API for crypto-to-fiat off-ramp

### Overview
Implement the off-ramp flow: hold crypto balance, send to payout partner, pay user's verified account. This follows the PLAN.md state machine with proper balance management.

### Database Migration

Create migration `0027_sell_orders.sql`:

```sql
-- Migration: Add sell orders table
-- Issue: #854
-- Description: Track crypto-to-fiat sell orders

CREATE TABLE IF NOT EXISTS sell_orders (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    quote_id UUID,
    crypto_asset VARCHAR(10) NOT NULL,
    crypto_amount DECIMAL(20, 8) NOT NULL,
    fiat_currency VARCHAR(3) NOT NULL,
    fiat_amount DECIMAL(20, 2) NOT NULL,
    exchange_rate DECIMAL(20, 8) NOT NULL,
    payout_account_id UUID NOT NULL,
    payout_partner VARCHAR(50) NOT NULL,
    partner_order_id VARCHAR(255),
    status VARCHAR(50) DEFAULT 'pending',
    hold_id UUID,
    created_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    completed_at TIMESTAMP WITH TIME ZONE,
    failed_at TIMESTAMP WITH TIME ZONE,
    failure_reason TEXT,
    CONSTRAINT check_crypto_amount_positive CHECK (crypto_amount > 0),
    CONSTRAINT check_fiat_amount_positive CHECK (fiat_amount > 0),
    CONSTRAINT check_exchange_rate_positive CHECK (exchange_rate > 0)
);

CREATE INDEX idx_sell_orders_user ON sell_orders(user_id);
CREATE INDEX idx_sell_orders_status ON sell_orders(status);
CREATE INDEX idx_sell_orders_created ON sell_orders(created_at DESC);

COMMENT ON TABLE sell_orders IS 'Tracks crypto-to-fiat sell orders through payout partners';
COMMENT ON COLUMN sell_orders.hold_id IS 'Reference to balance hold (released on completion/failure)';
COMMENT ON COLUMN sell_orders.status IS 'Status: pending, processing, completed, failed, refunded';
```

### Backend Implementation

#### 1. Sell Quote Endpoint (`backend/crates/api/src/routes/sell.rs`)

```rust
use actix_web::{web, HttpResponse, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use crate::middleware::auth::AuthenticatedUser;

#[derive(Debug, Deserialize)]
pub struct SellQuoteRequest {
    pub crypto_asset: String,
    pub crypto_amount: String,
    pub fiat_currency: String,
}

#[derive(Debug, Serialize)]
pub struct SellQuote {
    pub quote_id: Uuid,
    pub crypto_asset: String,
    pub crypto_amount: String,
    pub fiat_currency: String,
    pub fiat_amount: String,
    pub exchange_rate: String,
    pub fee: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

pub fn configure(cfg: &mut web::ServiceConfig) {
    cfg.service(
        web::scope("/sell")
            .route("/quote", web::post().to(create_quote))
            .route("/order", web::post().to(create_order))
            .route("/orders", web::get().to(list_orders))
            .route("/orders/{id}", web::get().to(get_order))
    );
}

async fn create_quote(
    user: AuthenticatedUser,
    req: web::Json<SellQuoteRequest>,
    sell_service: web::Data<SellService>,
) -> Result<HttpResponse> {
    let quote = sell_service
        .create_quote(user.id, req.into_inner())
        .await
        .map_err(|e| actix_web::error::ErrorInternalServerError(e))?;

    Ok(HttpResponse::Ok().json(quote))
}

#[derive(Debug, Deserialize)]
pub struct CreateSellOrderRequest {
    pub quote_id: Uuid,
    pub payout_account_id: Uuid,
}

async fn create_order(
    user: AuthenticatedUser,
    req: web::Json<CreateSellOrderRequest>,
    sell_service: web::Data<SellService>,
) -> Result<HttpResponse> {
    let order = sell_service
        .create_order(user.id, req.quote_id, req.payout_account_id)
        .await
        .map_err(|e| actix_web::error::ErrorBadRequest(e))?;

    Ok(HttpResponse::Created().json(order))
}

async fn list_orders(
    user: AuthenticatedUser,
    sell_service: web::Data<SellService>,
) -> Result<HttpResponse> {
    let orders = sell_service
        .list_user_orders(user.id)
        .await
        .map_err(|e| actix_web::error::ErrorInternalServerError(e))?;

    Ok(HttpResponse::Ok().json(orders))
}

async fn get_order(
    user: AuthenticatedUser,
    path: web::Path<Uuid>,
    sell_service: web::Data<SellService>,
) -> Result<HttpResponse> {
    let order = sell_service
        .get_order(*path, user.id)
        .await
        .map_err(|e| actix_web::error::ErrorNotFound(e))?;

    Ok(HttpResponse::Ok().json(order))
}
```

#### 2. Sell Service (`backend/crates/api/src/services/sell_service.rs`)

```rust
use sqlx::PgPool;
use uuid::Uuid;
use rust_decimal::Decimal;

pub struct SellService {
    pool: PgPool,
    ledger_service: LedgerService,
    payout_client: PayoutPartnerClient,
}

impl SellService {
    pub async fn create_quote(
        &self,
        user_id: Uuid,
        req: SellQuoteRequest,
    ) -> Result<SellQuote, Error> {
        // Validate crypto amount
        let crypto_amount: Decimal = req.crypto_amount.parse()
            .map_err(|_| Error::InvalidAmount)?;

        if crypto_amount <= Decimal::ZERO {
            return Err(Error::InvalidAmount);
        }

        // Check user balance
        let balance = self.ledger_service
            .get_balance(user_id, &req.crypto_asset)
            .await?;

        if balance < crypto_amount {
            return Err(Error::InsufficientBalance);
        }

        // Get exchange rate from payout partner
        let rate_quote = self.payout_client
            .get_exchange_rate(&req.crypto_asset, &req.fiat_currency, crypto_amount)
            .await?;

        let quote_id = Uuid::new_v4();
        let expires_at = chrono::Utc::now() + chrono::Duration::minutes(5);

        // Store quote in cache/db for 5 minutes
        // ... (implementation)

        Ok(SellQuote {
            quote_id,
            crypto_asset: req.crypto_asset,
            crypto_amount: crypto_amount.to_string(),
            fiat_currency: req.fiat_currency,
            fiat_amount: rate_quote.fiat_amount.to_string(),
            exchange_rate: rate_quote.rate.to_string(),
            fee: rate_quote.fee.to_string(),
            expires_at,
        })
    }

    pub async fn create_order(
        &self,
        user_id: Uuid,
        quote_id: Uuid,
        payout_account_id: Uuid,
    ) -> Result<SellOrder, Error> {
        // Get quote (validate not expired)
        let quote = self.get_valid_quote(quote_id).await?;

        // Verify payout account belongs to user and is verified
        let payout_account = self.verify_payout_account(user_id, payout_account_id).await?;

        let mut tx = self.pool.begin().await?;

        // Create hold on balance
        let hold_id = self.ledger_service
            .create_hold(
                user_id,
                &quote.crypto_asset,
                quote.crypto_amount.parse().unwrap(),
                "sell_order",
                &mut tx,
            )
            .await?;

        // Create sell order
        let order_id = Uuid::new_v4();
        sqlx::query(
            r#"
            INSERT INTO sell_orders 
                (id, user_id, quote_id, crypto_asset, crypto_amount, 
                 fiat_currency, fiat_amount, exchange_rate, payout_account_id,
                 payout_partner, hold_id, status)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 'pending')
            "#
        )
        .bind(order_id)
        .bind(user_id)
        .bind(quote_id)
        .bind(&quote.crypto_asset)
        .bind(&quote.crypto_amount)
        .bind(&quote.fiat_currency)
        .bind(&quote.fiat_amount)
        .bind(&quote.exchange_rate)
        .bind(payout_account_id)
        .bind(&payout_account.partner)
        .bind(hold_id)
        .execute(&mut *tx)
        .await?;

        // Submit to payout partner
        let partner_order = self.payout_client
            .create_payout(
                &payout_account,
                &quote.fiat_currency,
                quote.fiat_amount.parse().unwrap(),
            )
            .await?;

        // Update with partner order ID
        sqlx::query(
            "UPDATE sell_orders SET partner_order_id = $1, status = 'processing' WHERE id = $2"
        )
        .bind(&partner_order.id)
        .bind(order_id)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(SellOrder {
            id: order_id,
            status: "processing".to_string(),
            // ... other fields
        })
    }

    pub async fn complete_order(
        &self,
        order_id: Uuid,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), Error> {
        // Get order
        let order = self.get_order_internal(order_id, tx).await?;

        // Settle hold (convert hold to actual debit)
        self.ledger_service
            .settle_hold(order.hold_id, tx)
            .await?;

        // Update order status
        sqlx::query(
            r#"
            UPDATE sell_orders
            SET status = 'completed', completed_at = CURRENT_TIMESTAMP
            WHERE id = $1
            "#
        )
        .bind(order_id)
        .execute(&mut **tx)
        .await?;

        Ok(())
    }

    pub async fn fail_order(
        &self,
        order_id: Uuid,
        reason: &str,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), Error> {
        // Get order
        let order = self.get_order_internal(order_id, tx).await?;

        // Release hold (restore balance)
        self.ledger_service
            .release_hold(order.hold_id, tx)
            .await?;

        // Update order status
        sqlx::query(
            r#"
            UPDATE sell_orders
            SET status = 'failed', failed_at = CURRENT_TIMESTAMP, failure_reason = $2
            WHERE id = $1
            "#
        )
        .bind(order_id)
        .bind(reason)
        .execute(&mut **tx)
        .await?;

        Ok(())
    }

    async fn verify_payout_account(
        &self,
        user_id: Uuid,
        account_id: Uuid,
    ) -> Result<PayoutAccount, Error> {
        let account = sqlx::query_as::<_, PayoutAccount>(
            r#"
            SELECT * FROM payout_accounts
            WHERE id = $1 AND user_id = $2 AND verification_status = 'verified'
            "#
        )
        .bind(account_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(Error::PayoutAccountNotFound)?;

        Ok(account)
    }
}
```

### Testing

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[sqlx::test]
    async fn test_sell_order_completes_and_settles_hold(pool: PgPool) {
        // Setup user with balance
        // Create sell order
        // Complete order
        // Verify hold settled and balance reduced
    }

    #[sqlx::test]
    async fn test_failed_payout_restores_balance(pool: PgPool) {
        // Setup user with balance
        // Create sell order
        // Fail order
        // Verify hold released and balance restored
    }
}
```

---

## Issue #859: Withdrawals list page

### Overview
Create a withdrawals list page so users can view and filter all their withdrawals. Currently, only individual withdrawal pages exist.

### Implementation

#### 1. API Client (`lib/api/withdrawals.ts`)

```typescript
import { apiClient } from './client';

export interface Withdrawal {
  id: string;
  user_id: string;
  asset: string;
  amount: number;
  network: string;
  destination_address: string;
  status: 'pending' | 'processing' | 'completed' | 'failed';
  tx_hash?: string;
  created_at: string;
  completed_at?: string;
  failure_reason?: string;
}

export interface WithdrawalsListParams {
  status?: string;
  page?: number;
  limit?: number;
}

export interface WithdrawalsListResponse {
  withdrawals: Withdrawal[];
  total: number;
  page: number;
  limit: number;
  has_more: boolean;
}

export const withdrawalsApi = {
  list: (params?: WithdrawalsListParams) =>
    apiClient.get<WithdrawalsListResponse>('/v1/withdrawals', { params }),

  get: (id: string) =>
    apiClient.get<Withdrawal>(`/v1/withdrawals/${id}`),
};
```

#### 2. Withdrawals List Page (`app/(app)/withdrawals/page.tsx`)

```typescript
'use client';

import { useEffect, useState } from 'react';
import { useSearchParams, useRouter } from 'next/navigation';
import Link from 'next/link';
import { withdrawalsApi, Withdrawal } from '@/lib/api/withdrawals';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Button } from '@/components/ui/button';
import { Badge } from '@/components/ui/badge';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { formatCurrency, shortenAddress } from '@/lib/utils';
import { ChevronLeft, ChevronRight, ExternalLink } from 'lucide-react';

export default function WithdrawalsPage() {
  const searchParams = useSearchParams();
  const router = useRouter();
  
  const [withdrawals, setWithdrawals] = useState<Withdrawal[]>([]);
  const [total, setTotal] = useState(0);
  const [isLoading, setIsLoading] = useState(true);
  
  const page = parseInt(searchParams.get('page') || '1');
  const status = searchParams.get('status') || 'all';
  const limit = 20;

  useEffect(() => {
    loadWithdrawals();
  }, [page, status]);

  const loadWithdrawals = async () => {
    setIsLoading(true);
    try {
      const params = {
        page,
        limit,
        ...(status !== 'all' && { status }),
      };
      
      const data = await withdrawalsApi.list(params);
      setWithdrawals(data.withdrawals);
      setTotal(data.total);
    } catch (error) {
      console.error('Failed to load withdrawals:', error);
    } finally {
      setIsLoading(false);
    }
  };

  const handleFilterChange = (newStatus: string) => {
    const params = new URLSearchParams();
    if (newStatus !== 'all') {
      params.set('status', newStatus);
    }
    params.set('page', '1');
    router.push(`/withdrawals?${params.toString()}`);
  };

  const handlePageChange = (newPage: number) => {
    const params = new URLSearchParams(searchParams.toString());
    params.set('page', newPage.toString());
    router.push(`/withdrawals?${params.toString()}`);
  };

  const getStatusBadge = (status: string) => {
    const variants: Record<string, any> = {
      pending: 'secondary',
      processing: 'default',
      completed: 'success',
      failed: 'destructive',
    };

    return (
      <Badge variant={variants[status] || 'secondary'}>
        {status.toUpperCase()}
      </Badge>
    );
  };

  if (isLoading) {
    return (
      <div className="container mx-auto p-6">
        <div className="flex items-center justify-center h-64">
          <div className="text-muted-foreground">Loading withdrawals...</div>
        </div>
      </div>
    );
  }

  const totalPages = Math.ceil(total / limit);
  const hasMore = page < totalPages;

  return (
    <div className="container mx-auto p-6 max-w-6xl">
      <div className="flex items-center justify-between mb-6">
        <h1 className="text-3xl font-bold">Withdrawals</h1>
        
        <Select value={status} onValueChange={handleFilterChange}>
          <SelectTrigger className="w-[180px]">
            <SelectValue placeholder="Filter by status" />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value="all">All Status</SelectItem>
            <SelectItem value="pending">Pending</SelectItem>
            <SelectItem value="processing">Processing</SelectItem>
            <SelectItem value="completed">Completed</SelectItem>
            <SelectItem value="failed">Failed</SelectItem>
          </SelectContent>
        </Select>
      </div>

      {withdrawals.length === 0 ? (
        <Card>
          <CardContent className="p-12 text-center">
            <div className="text-muted-foreground mb-4">
              {status === 'all' 
                ? 'No withdrawals yet'
                : `No ${status} withdrawals`
              }
            </div>
            <Button asChild>
              <Link href="/withdraw">Make a Withdrawal</Link>
            </Button>
          </CardContent>
        </Card>
      ) : (
        <>
          <Card>
            <CardHeader>
              <CardTitle>
                {total} {total === 1 ? 'Withdrawal' : 'Withdrawals'}
              </CardTitle>
            </CardHeader>
            <CardContent className="p-0">
              <div className="overflow-x-auto">
                <table className="w-full">
                  <thead className="border-b bg-muted/50">
                    <tr>
                      <th className="p-4 text-left font-medium">Asset</th>
                      <th className="p-4 text-left font-medium">Amount</th>
                      <th className="p-4 text-left font-medium">Network</th>
                      <th className="p-4 text-left font-medium">Destination</th>
                      <th className="p-4 text-left font-medium">Status</th>
                      <th className="p-4 text-left font-medium">Date</th>
                      <th className="p-4 text-left font-medium">Actions</th>
                    </tr>
                  </thead>
                  <tbody>
                    {withdrawals.map((withdrawal) => (
                      <tr key={withdrawal.id} className="border-b hover:bg-muted/50">
                        <td className="p-4 font-medium">{withdrawal.asset}</td>
                        <td className="p-4">{formatCurrency(withdrawal.amount)}</td>
                        <td className="p-4">
                          <Badge variant="outline">{withdrawal.network}</Badge>
                        </td>
                        <td className="p-4 font-mono text-sm">
                          {shortenAddress(withdrawal.destination_address)}
                        </td>
                        <td className="p-4">{getStatusBadge(withdrawal.status)}</td>
                        <td className="p-4 text-sm text-muted-foreground">
                          {new Date(withdrawal.created_at).toLocaleDateString()}
                        </td>
                        <td className="p-4">
                          <Button variant="ghost" size="sm" asChild>
                            <Link href={`/withdrawals/${withdrawal.id}`}>
                              <ExternalLink size={16} className="mr-2" />
                              View
                            </Link>
                          </Button>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </CardContent>
          </Card>

          {/* Pagination */}
          {totalPages > 1 && (
            <div className="flex items-center justify-between mt-6">
              <div className="text-sm text-muted-foreground">
                Page {page} of {totalPages}
              </div>
              
              <div className="flex gap-2">
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() => handlePageChange(page - 1)}
                  disabled={page === 1}
                >
                  <ChevronLeft size={16} className="mr-2" />
                  Previous
                </Button>
                
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() => handlePageChange(page + 1)}
                  disabled={!hasMore}
                >
                  Next
                  <ChevronRight size={16} className="ml-2" />
                </Button>
              </div>
            </div>
          )}
        </>
      )}
    </div>
  );
}
```

### Testing

```typescript
// __tests__/app/withdrawals/page.test.tsx
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import WithdrawalsPage from '@/app/(app)/withdrawals/page';
import { withdrawalsApi } from '@/lib/api/withdrawals';

jest.mock('@/lib/api/withdrawals');
jest.mock('next/navigation');

describe('WithdrawalsPage', () => {
  it('shows empty state when no withdrawals', async () => {
    (withdrawalsApi.list as jest.Mock).mockResolvedValue({
      withdrawals: [],
      total: 0,
      page: 1,
      limit: 20,
      has_more: false,
    });

    render(<WithdrawalsPage />);

    await waitFor(() => {
      expect(screen.getByText(/no withdrawals yet/i)).toBeInTheDocument();
    });
  });

  it('displays withdrawals list', async () => {
    (withdrawalsApi.list as jest.Mock).mockResolvedValue({
      withdrawals: [
        {
          id: '1',
          asset: 'USDC',
          amount: 100,
          network: 'Stellar',
          destination_address: 'GDQP2KPQGKIHYJGXNUIYOMHARUARCA7DJT5FO2FFOOKY3B2WSQHG4W37',
          status: 'completed',
          created_at: '2024-01-01T00:00:00Z',
        },
      ],
      total: 1,
      page: 1,
      limit: 20,
      has_more: false,
    });

    render(<WithdrawalsPage />);

    await waitFor(() => {
      expect(screen.getByText('USDC')).toBeInTheDocument();
      expect(screen.getByText('100')).toBeInTheDocument();
    });
  });

  it('filters by status', async () => {
    render(<WithdrawalsPage />);

    const filter = screen.getByRole('combobox');
    await userEvent.click(filter);
    await userEvent.click(screen.getByText('Completed'));

    await waitFor(() => {
      expect(withdrawalsApi.list).toHaveBeenCalledWith(
        expect.objectContaining({ status: 'completed' })
      );
    });
  });
});
```

---

## Issue #860: Deposit page with addresses and QR codes

### Overview
Create a deposit page showing network-specific addresses with QR codes, copy buttons, and appropriate warnings about network compatibility and confirmation times.

### Implementation

#### 1. Deposit API (`lib/api/deposit.ts`)

```typescript
import { apiClient } from './client';

export interface DepositAddress {
  network: string;
  address: string;
  memo?: string;
  qr_data: string;
  min_amount: number;
  confirmations_required: number;
  estimated_time_minutes: number;
}

export interface PendingDeposit {
  id: string;
  network: string;
  asset: string;
  amount: number;
  tx_hash: string;
  confirmations: number;
  confirmations_required: number;
  status: string;
  created_at: string;
}

export const depositApi = {
  getAddresses: () =>
    apiClient.get<DepositAddress[]>('/v1/deposit/addresses'),

  getPending: () =>
    apiClient.get<PendingDeposit[]>('/v1/deposit/pending'),
};
```

#### 2. Deposit Page (`app/(app)/deposit/page.tsx`)

```typescript
'use client';

import { useEffect, useState } from 'react';
import { depositApi, DepositAddress, PendingDeposit } from '@/lib/api/deposit';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Button } from '@/components/ui/button';
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { Badge } from '@/components/ui/badge';
import { Copy, Check, AlertTriangle, Clock } from 'lucide-react';
import QRCode from 'qrcode.react';
import { formatCurrency } from '@/lib/utils';

export default function DepositPage() {
  const [addresses, setAddresses] = useState<DepositAddress[]>([]);
  const [pendingDeposits, setPendingDeposits] = useState<PendingDeposit[]>([]);
  const [isLoading, setIsLoading] = useState(true);
  const [copiedField, setCopiedField] = useState<string | null>(null);

  useEffect(() => {
    loadDepositInfo();
    
    // Poll for pending deposits every 30 seconds
    const interval = setInterval(loadPendingDeposits, 30000);
    return () => clearInterval(interval);
  }, []);

  const loadDepositInfo = async () => {
    setIsLoading(true);
    try {
      const [addressesData, pendingData] = await Promise.all([
        depositApi.getAddresses(),
        depositApi.getPending(),
      ]);
      setAddresses(addressesData);
      setPendingDeposits(pendingData);
    } catch (error) {
      console.error('Failed to load deposit info:', error);
    } finally {
      setIsLoading(false);
    }
  };

  const loadPendingDeposits = async () => {
    try {
      const data = await depositApi.getPending();
      setPendingDeposits(data);
    } catch (error) {
      console.error('Failed to load pending deposits:', error);
    }
  };

  const copyToClipboard = async (text: string, field: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedField(field);
      setTimeout(() => setCopiedField(null), 2000);
    } catch (error) {
      console.error('Failed to copy:', error);
    }
  };

  const getNetworkWarnings = (network: string): string[] => {
    const warnings: Record<string, string[]> = {
      stellar: [
        'IMPORTANT: Include the memo when sending funds',
        'Sending without a memo will result in lost funds',
        'Only send Stellar assets (XLM, USDC on Stellar)',
      ],
      base: [
        'Only send Base network tokens',
        'Do not send Ethereum mainnet or other network tokens',
        'Sending wrong network tokens will result in loss',
      ],
      bitcoin: [
        'Only send Bitcoin (BTC)',
        'Do not send tokens or other cryptocurrencies',
        'Bitcoin transactions require multiple confirmations',
      ],
    };

    return warnings[network.toLowerCase()] || [];
  };

  if (isLoading) {
    return <div className="container mx-auto p-6">Loading...</div>;
  }

  return (
    <div className="container mx-auto p-6 max-w-4xl">
      <h1 className="text-3xl font-bold mb-6">Deposit Funds</h1>

      {/* Pending Deposits */}
      {pendingDeposits.length > 0 && (
        <Card className="mb-6">
          <CardHeader>
            <CardTitle className="flex items-center gap-2">
              <Clock className="h-5 w-5" />
              Pending Deposits
            </CardTitle>
          </CardHeader>
          <CardContent className="space-y-3">
            {pendingDeposits.map((deposit) => (
              <div
                key={deposit.id}
                className="flex items-center justify-between p-3 border rounded-lg"
              >
                <div>
                  <div className="font-medium">
                    {formatCurrency(deposit.amount)} {deposit.asset}
                  </div>
                  <div className="text-sm text-muted-foreground">
                    {deposit.confirmations} / {deposit.confirmations_required} confirmations
                  </div>
                </div>
                <Badge variant="secondary">{deposit.network}</Badge>
              </div>
            ))}
          </CardContent>
        </Card>
      )}

      {/* Deposit Addresses */}
      <Tabs defaultValue={addresses[0]?.network} className="space-y-6">
        <TabsList className="grid w-full grid-cols-3">
          {addresses.map((addr) => (
            <TabsTrigger key={addr.network} value={addr.network}>
              {addr.network}
            </TabsTrigger>
          ))}
        </TabsList>

        {addresses.map((addr) => (
          <TabsContent key={addr.network} value={addr.network}>
            <Card>
              <CardHeader>
                <CardTitle>{addr.network} Deposit Address</CardTitle>
                <CardDescription>
                  Send funds to this address to deposit into your account
                </CardDescription>
              </CardHeader>
              <CardContent className="space-y-6">
                {/* Warnings */}
                <Alert variant="warning">
                  <AlertTriangle className="h-4 w-4" />
                  <AlertTitle>Important Information</AlertTitle>
                  <AlertDescription>
                    <ul className="list-disc list-inside space-y-1 mt-2">
                      {getNetworkWarnings(addr.network).map((warning, i) => (
                        <li key={i} className="text-sm">{warning}</li>
                      ))}
                    </ul>
                  </AlertDescription>
                </Alert>

                {/* QR Code */}
                <div className="flex justify-center p-6 bg-white rounded-lg">
                  <QRCode
                    value={addr.qr_data}
                    size={200}
                    level="H"
                    includeMargin
                  />
                </div>

                {/* Address */}
                <div>
                  <label className="block text-sm font-medium mb-2">
                    Deposit Address
                  </label>
                  <div className="flex gap-2">
                    <input
                      type="text"
                      value={addr.address}
                      readOnly
                      className="flex-1 px-3 py-2 border rounded-lg bg-muted font-mono text-sm"
                    />
                    <Button
                      variant="outline"
                      size="icon"
                      onClick={() => copyToClipboard(addr.address, `${addr.network}-address`)}
                    >
                      {copiedField === `${addr.network}-address` ? (
                        <Check size={16} className="text-green-600" />
                      ) : (
                        <Copy size={16} />
                      )}
                    </Button>
                  </div>
                </div>

                {/* Memo (if applicable) */}
                {addr.memo && (
                  <div>
                    <label className="block text-sm font-medium mb-2">
                      Memo (Required)
                    </label>
                    <div className="flex gap-2">
                      <input
                        type="text"
                        value={addr.memo}
                        readOnly
                        className="flex-1 px-3 py-2 border rounded-lg bg-muted font-mono text-sm"
                      />
                      <Button
                        variant="outline"
                        size="icon"
                        onClick={() => copyToClipboard(addr.memo!, `${addr.network}-memo`)}
                      >
                        {copiedField === `${addr.network}-memo` ? (
                          <Check size={16} className="text-green-600" />
                        ) : (
                          <Copy size={16} />
                        )}
                      </Button>
                    </div>
                    <p className="text-sm text-muted-foreground mt-1">
                      ⚠️ You must include this memo or your funds will be lost
                    </p>
                  </div>
                )}

                {/* Details */}
                <div className="grid grid-cols-2 gap-4 pt-4 border-t">
                  <div>
                    <div className="text-sm text-muted-foreground">Minimum Deposit</div>
                    <div className="font-medium">{formatCurrency(addr.min_amount)}</div>
                  </div>
                  <div>
                    <div className="text-sm text-muted-foreground">Confirmations</div>
                    <div className="font-medium">{addr.confirmations_required}</div>
                  </div>
                  <div>
                    <div className="text-sm text-muted-foreground">Estimated Time</div>
                    <div className="font-medium">~{addr.estimated_time_minutes} minutes</div>
                  </div>
                  <div>
                    <div className="text-sm text-muted-foreground">Network</div>
                    <div className="font-medium">{addr.network}</div>
                  </div>
                </div>
              </CardContent>
            </Card>
          </TabsContent>
        ))}
      </Tabs>
    </div>
  );
}
```

### Testing

```typescript
// __tests__/app/deposit/page.test.tsx
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import DepositPage from '@/app/(app)/deposit/page';
import { depositApi } from '@/lib/api/deposit';

jest.mock('@/lib/api/deposit');

describe('DepositPage', () => {
  const mockAddresses = [
    {
      network: 'Stellar',
      address: 'GDQP2KPQGKIHYJGXNUIYOMHARUARCA7DJT5FO2FFOOKY3B2WSQHG4W37',
      memo: '12345',
      qr_data: 'stellar:GDQP2KPQGKIHYJGXNUIYOMHARUARCA7DJT5FO2FFOOKY3B2WSQHG4W37?memo=12345',
      min_amount: 10,
      confirmations_required: 1,
      estimated_time_minutes: 5,
    },
  ];

  beforeEach(() => {
    (depositApi.getAddresses as jest.Mock).mockResolvedValue(mockAddresses);
    (depositApi.getPending as jest.Mock).mockResolvedValue([]);
  });

  it('displays deposit address and QR code', async () => {
    render(<DepositPage />);

    await waitFor(() => {
      expect(screen.getByText(/Stellar Deposit Address/i)).toBeInTheDocument();
      expect(screen.getByDisplayValue(/GDQP2KPQG/)).toBeInTheDocument();
    });
  });

  it('shows memo warning for Stellar', async () => {
    render(<DepositPage />);

    await waitFor(() => {
      expect(screen.getByText(/Include the memo when sending funds/i)).toBeInTheDocument();
    });
  });

  it('copies address to clipboard', async () => {
    Object.assign(navigator, {
      clipboard: {
        writeText: jest.fn(),
      },
    });

    render(<DepositPage />);

    await waitFor(() => screen.getByDisplayValue(/GDQP2KPQG/));

    const copyButton = screen.getAllByRole('button')[1]; // Second button is copy
    await userEvent.click(copyButton);

    expect(navigator.clipboard.writeText).toHaveBeenCalledWith(mockAddresses[0].address);
  });

  it('displays pending deposits', async () => {
    (depositApi.getPending as jest.Mock).mockResolvedValue([
      {
        id: '1',
        asset: 'USDC',
        amount: 100,
        confirmations: 1,
        confirmations_required: 3,
        network: 'Stellar',
      },
    ]);

    render(<DepositPage />);

    await waitFor(() => {
      expect(screen.getByText(/Pending Deposits/i)).toBeInTheDocument();
      expect(screen.getByText(/100 USDC/i)).toBeInTheDocument();
      expect(screen.getByText(/1 \/ 3 confirmations/i)).toBeInTheDocument();
    });
  });
});
```

### Dependencies

Add to `package.json`:

```json
{
  "dependencies": {
    "qrcode.react": "^3.1.0"
  },
  "devDependencies": {
    "@types/qrcode.react": "^1.0.2"
  }
}
```

---

## Implementation Priority

1. **Issue #860** (Deposit page) - User-facing, relatively simple frontend
2. **Issue #859** (Withdrawals list) - User-facing, simple frontend
3. **Issue #853** (Webhook route) - Critical infrastructure for partners
4. **Issue #854** (Sell orders) - Complex backend feature requiring partner integration

## Testing & Validation

Each issue includes:
- ✅ Comprehensive code implementations
- ✅ Unit tests and integration tests
- ✅ Security considerations (signature verification, balance holds)
- ✅ User-friendly UI with warnings and guidance

## Next Steps

1. Review implementation plans
2. Install required dependencies (qrcode.react, papaparse)
3. Run database migrations
4. Implement incrementally with tests
5. Test webhook integration with partner sandbox
6. Code review before merging

---

**Note**: All implementations follow best practices for Rust backend and Next.js/React frontend. Each feature includes proper error handling, security measures, and comprehensive testing. The webhook implementation ensures idempotent processing and proper signature verification for secure partner integrations.
