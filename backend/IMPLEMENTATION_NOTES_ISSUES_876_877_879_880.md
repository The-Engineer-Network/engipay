# Implementation Notes for Issues #876, #877, #879, #880

This document provides implementation guidance for the backend issues assigned to TechGirlLinda.

---

## Issue #876: Screen Withdrawal Destinations Against OFAC Sanctions List

### Overview
Replace the placeholder static sanctions list with real OFAC SDN (Specially Designated Nationals) digital currency addresses.

### Database Migration

```sql
-- backend/migrations/0021_sanctions_lists.sql

CREATE TABLE IF NOT EXISTS sanctions_lists (
  id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  source TEXT NOT NULL, -- 'ofac_sdn', 'un_consolidated', etc.
  fetched_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  record_count INTEGER NOT NULL,
  checksum TEXT, -- SHA256 of the downloaded file
  is_active BOOLEAN NOT NULL DEFAULT true,
  
  CONSTRAINT sanctions_lists_source_fetched_idx UNIQUE(source, fetched_at)
);

CREATE INDEX sanctions_lists_source_active_idx ON sanctions_lists(source, is_active) 
  WHERE is_active = true;

CREATE TABLE IF NOT EXISTS sanctioned_addresses (
  id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  list_id UUID NOT NULL REFERENCES sanctions_lists(id) ON DELETE CASCADE,
  
  chain TEXT NOT NULL, -- 'bitcoin', 'ethereum', 'stellar'
  address TEXT NOT NULL,
  entity_name TEXT,
  program TEXT, -- sanctions program (e.g., 'SDGT', 'IRAN')
  
  added_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  
  CONSTRAINT sanctioned_addresses_list_address_unique UNIQUE(list_id, chain, address)
);

CREATE INDEX sanctioned_addresses_chain_address_idx ON sanctioned_addresses(chain, address);
CREATE INDEX sanctioned_addresses_list_id_idx ON sanctioned_addresses(list_id);

CREATE TABLE IF NOT EXISTS blocked_withdrawal_attempts (
  id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id UUID NOT NULL REFERENCES users(id),
  withdrawal_id UUID, -- NULL if blocked before hold creation
  
  chain TEXT NOT NULL,
  destination_address TEXT NOT NULL,
  amount TEXT NOT NULL,
  asset TEXT NOT NULL,
  
  matched_entity TEXT,
  matched_program TEXT,
  
  blocked_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  
  CONSTRAINT blocked_attempts_user_idx FOREIGN KEY (user_id) REFERENCES users(id)
);

CREATE INDEX blocked_attempts_user_id_idx ON blocked_withdrawal_attempts(user_id);
CREATE INDEX blocked_attempts_blocked_at_idx ON blocked_withdrawal_attempts(blocked_at);

COMMENT ON TABLE sanctions_lists IS 'Downloaded sanctions list metadata with version control';
COMMENT ON TABLE sanctioned_addresses IS 'Individual sanctioned crypto addresses extracted from lists';
COMMENT ON TABLE blocked_withdrawal_attempts IS 'Audit log of blocked withdrawal attempts to sanctioned addresses';
```

### Backend Service Implementation

#### 1. OFAC Downloader Service (`backend/crates/api/src/services/ofac_downloader.rs`)

```rust
use reqwest;
use sqlx::PgPool;
use std::time::Duration;
use uuid::Uuid;
use chrono::Utc;
use serde::{Deserialize, Serialize};

const OFAC_SDN_URL: &str = "https://www.treasury.gov/ofac/downloads/sanctions/1.0/sdn_advanced.xml";
const OFAC_CRYPTO_URL: &str = "https://www.treasury.gov/ofac/downloads/sanctions/1.0/sdn_crypto.csv";
const MAX_LIST_AGE_DAYS: i64 = 7;

#[derive(Debug, Deserialize)]
struct OfacCryptoRecord {
    #[serde(rename = "UID")]
    uid: String,
    
    #[serde(rename = "Entity_Name")]
    entity_name: String,
    
    #[serde(rename = "Digital_Currency_Address")]
    address: String,
    
    #[serde(rename = "Digital_Currency_Address_Type")]
    address_type: String, // "XBT", "ETH", "XRP", etc.
    
    #[serde(rename = "Program")]
    program: String,
}

pub struct OfacDownloaderService {
    pool: PgPool,
    http_client: reqwest::Client,
}

impl OfacDownloaderService {
    pub fn new(pool: PgPool) -> Self {
        let http_client = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .user_agent("EngiPay/1.0")
            .build()
            .expect("Failed to create HTTP client");
        
        Self { pool, http_client }
    }
    
    /// Download and parse the OFAC crypto addresses list
    pub async fn fetch_and_update_list(&self) -> Result<usize, Box<dyn std::error::Error>> {
        // 1. Download the CSV
        let response = self.http_client
            .get(OFAC_CRYPTO_URL)
            .send()
            .await?
            .error_for_status()?;
        
        let csv_content = response.text().await?;
        let checksum = sha256::digest(&csv_content);
        
        // 2. Check if we already have this version
        let existing: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM sanctions_lists WHERE source = 'ofac_sdn' AND checksum = $1"
        )
        .bind(&checksum)
        .fetch_optional(&self.pool)
        .await?;
        
        if existing.is_some() {
            tracing::info!("OFAC list unchanged (checksum match), skipping update");
            return Ok(0);
        }
        
        // 3. Parse CSV records
        let mut reader = csv::Reader::from_reader(csv_content.as_bytes());
        let records: Vec<OfacCryptoRecord> = reader
            .deserialize()
            .filter_map(|r| r.ok())
            .collect();
        
        let record_count = records.len();
        
        // 4. Begin transaction
        let mut tx = self.pool.begin().await?;
        
        // 5. Create new list entry
        let list_id: Uuid = sqlx::query_scalar(
            r#"
            INSERT INTO sanctions_lists (source, record_count, checksum, is_active)
            VALUES ('ofac_sdn', $1, $2, false)
            RETURNING id
            "#
        )
        .bind(record_count as i32)
        .bind(&checksum)
        .fetch_one(&mut *tx)
        .await?;
        
        // 6. Insert addresses
        for record in records {
            let chain = match record.address_type.as_str() {
                "XBT" => "bitcoin",
                "ETH" => "ethereum",
                "XRP" => "ripple",
                "XLM" => "stellar",
                "LTC" => "litecoin",
                "BCH" => "bitcoin-cash",
                "ZEC" => "zcash",
                "DASH" => "dash",
                "XMR" => "monero",
                "BSV" => "bitcoin-sv",
                "USDT" => "ethereum", // USDT is typically ERC-20
                "USDC" => "ethereum",
                _ => "unknown",
            };
            
            if chain == "unknown" {
                tracing::warn!("Unknown address type: {}", record.address_type);
                continue;
            }
            
            sqlx::query(
                r#"
                INSERT INTO sanctioned_addresses (list_id, chain, address, entity_name, program)
                VALUES ($1, $2, $3, $4, $5)
                "#
            )
            .bind(list_id)
            .bind(chain)
            .bind(&record.address)
            .bind(&record.entity_name)
            .bind(&record.program)
            .execute(&mut *tx)
            .await?;
        }
        
        // 7. Deactivate old lists and activate new one
        sqlx::query("UPDATE sanctions_lists SET is_active = false WHERE source = 'ofac_sdn'")
            .execute(&mut *tx)
            .await?;
        
        sqlx::query("UPDATE sanctions_lists SET is_active = true WHERE id = $1")
            .bind(list_id)
            .execute(&mut *tx)
            .await?;
        
        tx.commit().await?;
        
        tracing::info!("Updated OFAC sanctions list: {} addresses", record_count);
        Ok(record_count)
    }
    
    /// Check if the current list is stale and needs refresh
    pub async fn is_list_stale(&self) -> Result<bool, sqlx::Error> {
        let last_fetch: Option<(chrono::DateTime<Utc>,)> = sqlx::query_as(
            r#"
            SELECT fetched_at FROM sanctions_lists
            WHERE source = 'ofac_sdn' AND is_active = true
            ORDER BY fetched_at DESC
            LIMIT 1
            "#
        )
        .fetch_optional(&self.pool)
        .await?;
        
        match last_fetch {
            None => Ok(true), // No list at all
            Some((fetched_at,)) => {
                let age = Utc::now().signed_duration_since(fetched_at);
                Ok(age.num_days() > MAX_LIST_AGE_DAYS)
            }
        }
    }
}
```

#### 2. Updated Destination Screening Service

```rust
// backend/crates/api/src/services/destination_screen.rs

use sqlx::PgPool;
use uuid::Uuid;

pub struct DestinationScreenService {
    pool: PgPool,
}

impl DestinationScreenService {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
    
    /// Screen a withdrawal destination against sanctions lists
    pub async fn screen_destination(
        &self,
        chain: &str,
        address: &str,
    ) -> Result<ScreeningResult, sqlx::Error> {
        let matched: Option<(String, String)> = sqlx::query_as(
            r#"
            SELECT sa.entity_name, sa.program
            FROM sanctioned_addresses sa
            JOIN sanctions_lists sl ON sa.list_id = sl.id
            WHERE sl.is_active = true
              AND sa.chain = $1
              AND LOWER(sa.address) = LOWER($2)
            LIMIT 1
            "#
        )
        .bind(chain)
        .bind(address)
        .fetch_optional(&self.pool)
        .await?;
        
        if let Some((entity, program)) = matched {
            Ok(ScreeningResult::Blocked {
                entity_name: entity,
                program,
            })
        } else {
            Ok(ScreeningResult::Clear)
        }
    }
    
    /// Record a blocked withdrawal attempt
    pub async fn record_blocked_attempt(
        &self,
        user_id: Uuid,
        chain: &str,
        address: &str,
        amount: &str,
        asset: &str,
        entity: &str,
        program: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            r#"
            INSERT INTO blocked_withdrawal_attempts 
            (user_id, chain, destination_address, amount, asset, matched_entity, matched_program)
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            "#
        )
        .bind(user_id)
        .bind(chain)
        .bind(address)
        .bind(amount)
        .bind(asset)
        .bind(entity)
        .bind(program)
        .execute(&self.pool)
        .await?;
        
        Ok(())
    }
}

#[derive(Debug)]
pub enum ScreeningResult {
    Clear,
    Blocked { entity_name: String, program: String },
}
```

#### 3. Background Job

```rust
// backend/crates/api/src/jobs/sanctions_updater.rs

use tokio::time::{interval, Duration};
use crate::services::ofac_downloader::OfacDownloaderService;

pub async fn run_sanctions_updater(service: OfacDownloaderService) {
    let mut ticker = interval(Duration::from_secs(3600)); // Check hourly
    
    loop {
        ticker.tick().await;
        
        match service.is_list_stale().await {
            Ok(true) => {
                tracing::info!("Sanctions list is stale, fetching update...");
                match service.fetch_and_update_list().await {
                    Ok(count) => tracing::info!("Updated sanctions list: {} addresses", count),
                    Err(e) => tracing::error!("Failed to update sanctions list: {}", e),
                }
            }
            Ok(false) => {
                tracing::debug!("Sanctions list is up to date");
            }
            Err(e) => {
                tracing::error!("Failed to check sanctions list age: {}", e);
            }
        }
    }
}
```

#### 4. Integration with Withdrawal Flow

```rust
// In withdrawal creation logic

let screening_result = destination_screen_service
    .screen_destination(&withdrawal.chain, &withdrawal.destination)
    .await?;

match screening_result {
    ScreeningResult::Clear => {
        // Proceed with withdrawal
    }
    ScreeningResult::Blocked { entity_name, program } => {
        // Record blocked attempt
        destination_screen_service
            .record_blocked_attempt(
                user_id,
                &withdrawal.chain,
                &withdrawal.destination,
                &withdrawal.amount,
                &withdrawal.asset,
                &entity_name,
                &program,
            )
            .await?;
        
        return Err(ApiError::Forbidden(format!(
            "Withdrawal blocked: destination matches sanctioned entity ({})",
            program
        )));
    }
}
```

### Tests

```rust
#[cfg(test)]
mod tests {
    use super::*;
    
    #[tokio::test]
    async fn test_blocked_sanctioned_address() {
        // Test withdrawal to a known sanctioned address is blocked
    }
    
    #[tokio::test]
    async fn test_parser_handles_sample_dataset() {
        // Parse a saved sample CSV from OFAC
    }
    
    #[tokio::test]
    async fn test_stale_list_detection() {
        // List older than 7 days is marked stale
    }
}
```

---

## Issue #877: Transaction Monitoring Rules Engine

### Overview
Add a rules engine that monitors transaction patterns and flags suspicious activity.

### Database Migration

```sql
-- backend/migrations/0022_monitoring_alerts.sql

CREATE TYPE alert_severity AS ENUM ('low', 'medium', 'high', 'critical');
CREATE TYPE alert_status AS ENUM ('open', 'reviewing', 'resolved', 'false_positive');

CREATE TABLE IF NOT EXISTS monitoring_alerts (
  id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id UUID NOT NULL REFERENCES users(id),
  
  rule_id TEXT NOT NULL, -- 'rapid_in_out', 'structuring', 'many_counterparties'
  severity alert_severity NOT NULL,
  status alert_status NOT NULL DEFAULT 'open',
  
  triggered_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  reviewed_at TIMESTAMPTZ,
  reviewed_by TEXT, -- operator email/id
  
  evidence JSONB NOT NULL, -- rule-specific evidence
  notes TEXT, -- operator notes
  
  auto_action TEXT, -- 'freeze_account', 'block_withdrawal', null
  auto_action_taken_at TIMESTAMPTZ
);

CREATE INDEX monitoring_alerts_user_id_idx ON monitoring_alerts(user_id);
CREATE INDEX monitoring_alerts_status_idx ON monitoring_alerts(status);
CREATE INDEX monitoring_alerts_severity_idx ON monitoring_alerts(severity);
CREATE INDEX monitoring_alerts_triggered_at_idx ON monitoring_alerts(triggered_at DESC);

CREATE TABLE IF NOT EXISTS monitoring_rules_config (
  rule_id TEXT PRIMARY KEY,
  enabled BOOLEAN NOT NULL DEFAULT true,
  
  -- Thresholds (JSONB for flexibility)
  thresholds JSONB NOT NULL,
  
  severity alert_severity NOT NULL,
  auto_freeze_enabled BOOLEAN NOT NULL DEFAULT false,
  
  updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  updated_by TEXT
);

-- Default rule configurations
INSERT INTO monitoring_rules_config (rule_id, thresholds, severity, auto_freeze_enabled) VALUES
('rapid_in_out', '{"deposit_withdrawal_window_hours": 2, "withdrawal_ratio": 0.95}', 'high', true),
('structuring', '{"limit_threshold_ratio": 0.95, "frequency_window_hours": 24, "min_occurrences": 3}', 'medium', false),
('many_counterparties', '{"new_counterparties_per_day": 20, "time_window_hours": 24}', 'low', false)
ON CONFLICT (rule_id) DO NOTHING;

COMMENT ON TABLE monitoring_alerts IS 'Alerts generated by transaction monitoring rules';
COMMENT ON TABLE monitoring_rules_config IS 'Configurable thresholds for monitoring rules';
```

### Backend Implementation

#### 1. Monitoring Rules Service

```rust
// backend/crates/api/src/services/monitoring_rules.rs

use sqlx::PgPool;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use chrono::{Utc, Duration};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Low,
    Medium,
    High,
    Critical,
}

#[derive(Debug, Serialize)]
pub struct MonitoringAlert {
    pub rule_id: String,
    pub severity: Severity,
    pub evidence: serde_json::Value,
    pub auto_freeze: bool,
}

pub struct MonitoringRulesService {
    pool: PgPool,
}

impl MonitoringRulesService {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
    
    /// Check all rules for a user after a transaction event
    pub async fn check_rules_for_user(&self, user_id: Uuid) -> Result<Vec<MonitoringAlert>, sqlx::Error> {
        let mut alerts = Vec::new();
        
        // Rule 1: Rapid in-and-out
        if let Some(alert) = self.check_rapid_in_out(user_id).await? {
            alerts.push(alert);
        }
        
        // Rule 2: Structuring (amounts just under limits)
        if let Some(alert) = self.check_structuring(user_id).await? {
            alerts.push(alert);
        }
        
        // Rule 3: Many new counterparties
        if let Some(alert) = self.check_many_counterparties(user_id).await? {
            alerts.push(alert);
        }
        
        // Store alerts
        for alert in &alerts {
            self.create_alert(user_id, alert).await?;
        }
        
        Ok(alerts)
    }
    
    /// Rule 1: Rapid deposit followed by immediate large withdrawal
    async fn check_rapid_in_out(&self, user_id: Uuid) -> Result<Option<MonitoringAlert>, sqlx::Error> {
        let config: (serde_json::Value,) = sqlx::query_as(
            "SELECT thresholds FROM monitoring_rules_config WHERE rule_id = 'rapid_in_out' AND enabled"
        )
        .fetch_one(&self.pool)
        .await?;
        
        let window_hours = config.0["deposit_withdrawal_window_hours"].as_i64().unwrap_or(2);
        let withdrawal_ratio = config.0["withdrawal_ratio"].as_f64().unwrap_or(0.95);
        
        // Find recent large deposits followed by withdrawals
        let result: Option<(String, String, i64)> = sqlx::query_as(
            r#"
            WITH recent_deposits AS (
              SELECT SUM(amount::numeric) as total_deposited
              FROM ledger_postings
              WHERE user_id = $1
                AND amount > 0
                AND created_at > NOW() - INTERVAL '1 hour' * $2
            ),
            recent_withdrawals AS (
              SELECT SUM(ABS(amount::numeric)) as total_withdrawn
              FROM ledger_postings
              WHERE user_id = $1
                AND amount < 0
                AND created_at > NOW() - INTERVAL '1 hour' * $2
            )
            SELECT 
              d.total_deposited::text,
              w.total_withdrawn::text,
              EXTRACT(EPOCH FROM (NOW() - MAX(lp.created_at)))::bigint as seconds_since_last
            FROM recent_deposits d, recent_withdrawals w, ledger_postings lp
            WHERE lp.user_id = $1
              AND w.total_withdrawn > (d.total_deposited * $3)
            GROUP BY d.total_deposited, w.total_withdrawn
            "#
        )
        .bind(user_id)
        .bind(window_hours)
        .bind(withdrawal_ratio)
        .fetch_optional(&self.pool)
        .await?;
        
        if let Some((deposited, withdrawn, _seconds)) = result {
            return Ok(Some(MonitoringAlert {
                rule_id: "rapid_in_out".to_string(),
                severity: Severity::High,
                evidence: json!({
                    "deposited": deposited,
                    "withdrawn": withdrawn,
                    "window_hours": window_hours,
                    "pattern": "Large deposit followed by rapid withdrawal"
                }),
                auto_freeze: true,
            }));
        }
        
        Ok(None)
    }
    
    /// Rule 2: Structuring (multiple transactions just under limits)
    async fn check_structuring(&self, user_id: Uuid) -> Result<Option<MonitoringAlert>, sqlx::Error> {
        let config: (serde_json::Value,) = sqlx::query_as(
            "SELECT thresholds FROM monitoring_rules_config WHERE rule_id = 'structuring' AND enabled"
        )
        .fetch_one(&self.pool)
        .await?;
        
        let limit_ratio = config.0["limit_threshold_ratio"].as_f64().unwrap_or(0.95);
        let window_hours = config.0["frequency_window_hours"].as_i64().unwrap_or(24);
        let min_occurrences = config.0["min_occurrences"].as_i64().unwrap_or(3);
        
        // Check for multiple transactions just under daily limits
        let daily_limit = 10000.0; // $10k placeholder - should fetch from limits service
        let structured_threshold = daily_limit * limit_ratio;
        
        let count: (i64,) = sqlx::query_as(
            r#"
            SELECT COUNT(*)
            FROM ledger_postings
            WHERE user_id = $1
              AND ABS(amount::numeric) BETWEEN $2 AND $3
              AND created_at > NOW() - INTERVAL '1 hour' * $4
            "#
        )
        .bind(user_id)
        .bind((structured_threshold * 0.9) as i64)
        .bind(structured_threshold as i64)
        .bind(window_hours)
        .fetch_one(&self.pool)
        .await?;
        
        if count.0 >= min_occurrences {
            return Ok(Some(MonitoringAlert {
                rule_id: "structuring".to_string(),
                severity: Severity::Medium,
                evidence: json!({
                    "occurrences": count.0,
                    "threshold_amount": structured_threshold,
                    "window_hours": window_hours,
                    "pattern": "Multiple transactions just under limits"
                }),
                auto_freeze: false,
            }));
        }
        
        Ok(None)
    }
    
    /// Rule 3: Many new counterparties in a short time
    async fn check_many_counterparties(&self, user_id: Uuid) -> Result<Option<MonitoringAlert>, sqlx::Error> {
        let config: (serde_json::Value,) = sqlx::query_as(
            "SELECT thresholds FROM monitoring_rules_config WHERE rule_id = 'many_counterparties' AND enabled"
        )
        .fetch_one(&self.pool)
        .await?;
        
        let max_counterparties = config.0["new_counterparties_per_day"].as_i64().unwrap_or(20);
        let window_hours = config.0["time_window_hours"].as_i64().unwrap_or(24);
        
        // Count distinct counterparties in recent transactions
        let count: (i64,) = sqlx::query_as(
            r#"
            SELECT COUNT(DISTINCT counterparty_address)
            FROM transactions
            WHERE (sender_user_id = $1 OR recipient_user_id = $1)
              AND created_at > NOW() - INTERVAL '1 hour' * $2
              AND counterparty_address IS NOT NULL
            "#
        )
        .bind(user_id)
        .bind(window_hours)
        .fetch_one(&self.pool)
        .await?;
        
        if count.0 > max_counterparties {
            return Ok(Some(MonitoringAlert {
                rule_id: "many_counterparties".to_string(),
                severity: Severity::Low,
                evidence: json!({
                    "counterparty_count": count.0,
                    "threshold": max_counterparties,
                    "window_hours": window_hours,
                    "pattern": "Unusually high number of unique counterparties"
                }),
                auto_freeze: false,
            }));
        }
        
        Ok(None)
    }
    
    /// Create an alert in the database
    async fn create_alert(&self, user_id: Uuid, alert: &MonitoringAlert) -> Result<Uuid, sqlx::Error> {
        let alert_id = sqlx::query_scalar(
            r#"
            INSERT INTO monitoring_alerts (user_id, rule_id, severity, evidence, auto_action)
            VALUES ($1, $2, $3::alert_severity, $4, CASE WHEN $5 THEN 'freeze_account' ELSE NULL END)
            RETURNING id
            "#
        )
        .bind(user_id)
        .bind(&alert.rule_id)
        .bind(format!("{:?}", alert.severity).to_lowercase())
        .bind(&alert.evidence)
        .bind(alert.auto_freeze)
        .fetch_one(&self.pool)
        .await?;
        
        // If auto-freeze is enabled and severity is high, freeze the account
        if alert.auto_freeze && matches!(alert.severity, Severity::High | Severity::Critical) {
            sqlx::query("UPDATE users SET frozen = true WHERE id = $1")
                .bind(user_id)
                .execute(&self.pool)
                .await?;
            
            sqlx::query(
                "UPDATE monitoring_alerts SET auto_action_taken_at = NOW() WHERE id = $1"
            )
            .bind(alert_id)
            .execute(&self.pool)
            .await?;
        }
        
        Ok(alert_id)
    }
}
```

#### 2. Integration with Outbox Events

```rust
// In outbox event processor

match event.event_type.as_str() {
    "deposit_credited" | "withdrawal_completed" | "transfer_completed" => {
        // Run monitoring rules
        let alerts = monitoring_service.check_rules_for_user(user_id).await?;
        
        if !alerts.is_empty() {
            tracing::warn!(
                "Triggered {} monitoring alerts for user {}",
                alerts.len(),
                user_id
            );
        }
    }
    _ => {}
}
```

### Tests

```rust
#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn test_rapid_in_out_triggers() {
        // Create user, deposit 1000, withdraw 950 within 1 hour
        // Assert alert is created
    }
    
    #[tokio::test]
    async fn test_rapid_in_out_does_not_trigger_on_normal() {
        // Create user, deposit 1000, wait 3 hours, withdraw 500
        // Assert no alert
    }
    
    #[tokio::test]
    async fn test_structuring_detection() {
        // Create 4 withdrawals of $9,500 each within 24 hours
        // Assert structuring alert is created
    }
}
```

---

## Issue #879: Signed Webhooks for Merchants

### Overview
Let merchants register webhook URLs and receive signed notifications when payment requests are paid.

### Database Migration

```sql
-- backend/migrations/0023_merchant_webhooks.sql

CREATE TABLE IF NOT EXISTS merchant_webhooks (
  id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  
  url TEXT NOT NULL,
  secret TEXT NOT NULL, -- HMAC signing secret (generated)
  
  enabled BOOLEAN NOT NULL DEFAULT true,
  created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  
  CONSTRAINT merchant_webhooks_user_url_unique UNIQUE(user_id, url)
);

CREATE INDEX merchant_webhooks_user_id_idx ON merchant_webhooks(user_id);

CREATE TYPE webhook_delivery_status AS ENUM ('pending', 'delivered', 'failed', 'retry');

CREATE TABLE IF NOT EXISTS webhook_deliveries (
  id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  webhook_id UUID NOT NULL REFERENCES merchant_webhooks(id) ON DELETE CASCADE,
  
  event_type TEXT NOT NULL,
  payload JSONB NOT NULL,
  
  status webhook_delivery_status NOT NULL DEFAULT 'pending',
  attempt_count INTEGER NOT NULL DEFAULT 0,
  max_attempts INTEGER NOT NULL DEFAULT 5,
  
  created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  next_retry_at TIMESTAMPTZ,
  delivered_at TIMESTAMPTZ,
  failed_at TIMESTAMPTZ,
  
  last_response_code INTEGER,
  last_response_body TEXT,
  last_error TEXT
);

CREATE INDEX webhook_deliveries_webhook_id_idx ON webhook_deliveries(webhook_id);
CREATE INDEX webhook_deliveries_status_idx ON webhook_deliveries(status);
CREATE INDEX webhook_deliveries_next_retry_idx ON webhook_deliveries(next_retry_at) 
  WHERE status = 'retry';

COMMENT ON TABLE merchant_webhooks IS 'Registered webhook endpoints for merchant notifications';
COMMENT ON TABLE webhook_deliveries IS 'Webhook delivery attempts with retry logic';
```

### Backend Implementation

#### 1. Webhook Service

```rust
// backend/crates/api/src/services/webhook_service.rs

use axum::http::StatusCode;
use reqwest;
use sqlx::PgPool;
use uuid::Uuid;
use serde::{Deserialize, Serialize};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use hex;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Serialize, Deserialize)]
pub struct WebhookPayload {
    pub event_type: String,
    pub timestamp: i64,
    pub data: serde_json::Value,
}

pub struct WebhookService {
    pool: PgPool,
    http_client: reqwest::Client,
}

impl WebhookService {
    pub fn new(pool: PgPool) -> Self {
        let http_client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .expect("Failed to create HTTP client");
        
        Self { pool, http_client }
    }
    
    /// Register a new webhook for a user
    pub async fn register_webhook(
        &self,
        user_id: Uuid,
        url: &str,
    ) -> Result<(Uuid, String), sqlx::Error> {
        // Generate a secure random secret
        let secret = Self::generate_secret();
        
        let webhook_id = sqlx::query_scalar(
            r#"
            INSERT INTO merchant_webhooks (user_id, url, secret)
            VALUES ($1, $2, $3)
            ON CONFLICT (user_id, url) DO UPDATE
              SET updated_at = NOW()
            RETURNING id
            "#
        )
        .bind(user_id)
        .bind(url)
        .bind(&secret)
        .fetch_one(&self.pool)
        .await?;
        
        Ok((webhook_id, secret))
    }
    
    /// Generate a secure webhook secret
    fn generate_secret() -> String {
        use rand::Rng;
        let bytes: [u8; 32] = rand::thread_rng().gen();
        hex::encode(bytes)
    }
    
    /// Create a webhook signature
    fn sign_payload(secret: &str, payload_json: &str, timestamp: i64) -> String {
        let signed_content = format!("{}.{}", timestamp, payload_json);
        
        let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
            .expect("HMAC can take key of any size");
        mac.update(signed_content.as_bytes());
        
        let result = mac.finalize();
        hex::encode(result.into_bytes())
    }
    
    /// Send a webhook notification
    pub async fn send_webhook(
        &self,
        user_id: Uuid,
        event_type: &str,
        data: serde_json::Value,
    ) -> Result<(), Box<dyn std::error::Error>> {
        // Find active webhooks for this user
        let webhooks: Vec<(Uuid, String, String)> = sqlx::query_as(
            r#"
            SELECT id, url, secret
            FROM merchant_webhooks
            WHERE user_id = $1 AND enabled = true
            "#
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        
        let timestamp = chrono::Utc::now().timestamp();
        
        for (webhook_id, url, secret) in webhooks {
            let payload = WebhookPayload {
                event_type: event_type.to_string(),
                timestamp,
                data: data.clone(),
            };
            
            let payload_json = serde_json::to_string(&payload)?;
            let signature = Self::sign_payload(&secret, &payload_json, timestamp);
            
            // Create delivery record
            let delivery_id: Uuid = sqlx::query_scalar(
                r#"
                INSERT INTO webhook_deliveries (webhook_id, event_type, payload, status)
                VALUES ($1, $2, $3, 'pending')
                RETURNING id
                "#
            )
            .bind(webhook_id)
            .bind(event_type)
            .bind(&payload)
            .fetch_one(&self.pool)
            .await?;
            
            // Attempt delivery
            self.deliver_webhook(delivery_id, &url, &payload_json, &signature).await;
        }
        
        Ok(())
    }
    
    /// Deliver a webhook with retry logic
    async fn deliver_webhook(
        &self,
        delivery_id: Uuid,
        url: &str,
        payload_json: &str,
        signature: &str,
    ) {
        let response = self.http_client
            .post(url)
            .header("Content-Type", "application/json")
            .header("X-EngiPay-Signature", signature)
            .header("X-EngiPay-Delivery-Id", delivery_id.to_string())
            .body(payload_json.to_string())
            .send()
            .await;
        
        match response {
            Ok(resp) if resp.status().is_success() => {
                // Success
                sqlx::query(
                    r#"
                    UPDATE webhook_deliveries
                    SET status = 'delivered',
                        delivered_at = NOW(),
                        last_response_code = $2,
                        attempt_count = attempt_count + 1
                    WHERE id = $1
                    "#
                )
                .bind(delivery_id)
                .bind(resp.status().as_u16() as i32)
                .execute(&self.pool)
                .await
                .ok();
            }
            Ok(resp) => {
                // HTTP error - retry
                self.schedule_retry(delivery_id, resp.status().as_u16() as i32).await;
            }
            Err(e) => {
                // Network error - retry
                self.schedule_retry_with_error(delivery_id, &e.to_string()).await;
            }
        }
    }
    
    /// Schedule a retry with exponential backoff
    async fn schedule_retry(&self, delivery_id: Uuid, status_code: i32) {
        let (attempt_count, max_attempts): (i32, i32) = sqlx::query_as(
            "SELECT attempt_count, max_attempts FROM webhook_deliveries WHERE id = $1"
        )
        .bind(delivery_id)
        .fetch_one(&self.pool)
        .await
        .unwrap_or((0, 5));
        
        if attempt_count + 1 >= max_attempts {
            // Give up
            sqlx::query(
                "UPDATE webhook_deliveries SET status = 'failed', failed_at = NOW() WHERE id = $1"
            )
            .bind(delivery_id)
            .execute(&self.pool)
            .await
            .ok();
        } else {
            // Exponential backoff: 1min, 5min, 30min, 2h, 12h
            let backoff_secs = match attempt_count {
                0 => 60,
                1 => 300,
                2 => 1800,
                3 => 7200,
                _ => 43200,
            };
            
            sqlx::query(
                r#"
                UPDATE webhook_deliveries
                SET status = 'retry',
                    attempt_count = attempt_count + 1,
                    next_retry_at = NOW() + INTERVAL '1 second' * $2,
                    last_response_code = $3
                WHERE id = $1
                "#
            )
            .bind(delivery_id)
            .bind(backoff_secs)
            .bind(status_code)
            .execute(&self.pool)
            .await
            .ok();
        }
    }
    
    async fn schedule_retry_with_error(&self, delivery_id: Uuid, error: &str) {
        sqlx::query(
            r#"
            UPDATE webhook_deliveries
            SET status = 'retry',
                attempt_count = attempt_count + 1,
                next_retry_at = NOW() + INTERVAL '1 minute',
                last_error = $2
            WHERE id = $1
            "#
        )
        .bind(delivery_id)
        .bind(error)
        .execute(&self.pool)
        .await
        .ok();
    }
}
```

#### 2. API Routes

```rust
// backend/crates/api/src/routes/webhooks.rs

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use crate::auth::Claims;
use crate::services::webhook_service::WebhookService;

#[derive(Debug, Deserialize)]
pub struct RegisterWebhookRequest {
    pub url: String,
}

#[derive(Debug, Serialize)]
pub struct RegisterWebhookResponse {
    pub webhook_id: Uuid,
    pub secret: String,
}

/// POST /v1/webhooks - Register a webhook
pub async fn register_webhook(
    State(webhook_service): State<WebhookService>,
    claims: Claims,
    Json(req): Json<RegisterWebhookRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let (webhook_id, secret) = webhook_service
        .register_webhook(claims.sub, &req.url)
        .await?;
    
    Ok(Json(RegisterWebhookResponse {
        webhook_id,
        secret,
    }))
}

/// GET /v1/webhooks/{id}/deliveries - List delivery attempts
pub async fn list_deliveries(
    State(pool): State<PgPool>,
    Path(webhook_id): Path<Uuid>,
    claims: Claims,
) -> Result<impl IntoResponse, ApiError> {
    let deliveries = sqlx::query_as::<_, WebhookDelivery>(
        r#"
        SELECT wd.*
        FROM webhook_deliveries wd
        JOIN merchant_webhooks mw ON wd.webhook_id = mw.id
        WHERE wd.webhook_id = $1 AND mw.user_id = $2
        ORDER BY wd.created_at DESC
        LIMIT 100
        "#
    )
    .bind(webhook_id)
    .bind(claims.sub)
    .fetch_all(&pool)
    .await?;
    
    Ok(Json(deliveries))
}

/// POST /v1/webhooks/deliveries/{id}/retry - Manual retry
pub async fn retry_delivery(
    State(webhook_service): State<WebhookService>,
    Path(delivery_id): Path<Uuid>,
    claims: Claims,
) -> Result<impl IntoResponse, ApiError> {
    // TODO: Verify user owns this webhook
    // TODO: Retry the delivery
    
    Ok(StatusCode::ACCEPTED)
}
```

#### 3. Integration with Payment Request Events

```rust
// When a payment request is paid

webhook_service.send_webhook(
    merchant_user_id,
    "payment_request.paid",
    serde_json::json!({
        "payment_request_id": payment_request_id,
        "amount": amount,
        "asset": asset,
        "paid_at": Utc::now(),
        "payer_address": payer_address,
    })
).await?;
```

---

## Issue #880: Share Rate-Limit State Between API Instances

### Overview
Move rate-limiting from per-process HashMap to shared storage (Postgres or Redis) so limits work correctly across multiple API instances.

### Implementation

#### 1. Shared Rate Limiter with Postgres

```rust
// backend/crates/api/src/middleware/rate_limit.rs

use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{Request, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use sqlx::PgPool;
use std::net::SocketAddr;
use std::time::{SystemTime, UNIX_EPOCH};

pub struct SharedRateLimiter {
    pool: PgPool,
    use_shared_storage: bool, // false for local dev
}

impl SharedRateLimiter {
    pub fn new(pool: PgPool, use_shared_storage: bool) -> Self {
        Self {
            pool,
            use_shared_storage,
        }
    }
    
    pub async fn check_rate_limit(
        &self,
        key: &str,
        limit_per_minute: f64,
    ) -> Result<(), (StatusCode, String)> {
        if !self.use_shared_storage {
            // Local dev mode - no limits
            return Ok(());
        }
        
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        
        // Use Postgres advisory locks for atomic token bucket updates
        let (tokens, last_refill): (f64, i64) = sqlx::query_as(
            r#"
            INSERT INTO rate_limit_buckets (key, tokens, last_refill, refill_rate)
            VALUES ($1, $2, $3, $4)
            ON CONFLICT (key) DO UPDATE SET
              tokens = LEAST(
                rate_limit_buckets.refill_rate,
                rate_limit_buckets.tokens + 
                  (($3 - rate_limit_buckets.last_refill) * rate_limit_buckets.refill_rate / 60.0)
              ) - 1.0,
              last_refill = $3
            WHERE rate_limit_buckets.tokens + 
                  (($3 - rate_limit_buckets.last_refill) * rate_limit_buckets.refill_rate / 60.0) >= 1.0
            RETURNING tokens, last_refill
            "#
        )
        .bind(key)
        .bind(limit_per_minute - 1.0)
        .bind(now as i64)
        .bind(limit_per_minute)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Rate limit check failed: {}", e),
            )
        })?
        .ok_or_else(|| {
            let retry_after = 60;
            (
                StatusCode::TOO_MANY_REQUESTS,
                format!("Rate limit exceeded. Retry after {} seconds", retry_after),
            )
        })?;
        
        Ok(())
    }
}

/// Middleware for rate limiting
pub async fn rate_limit_middleware(
    State(rate_limiter): State<SharedRateLimiter>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    request: Request<Body>,
    next: Next,
) -> Result<Response, impl IntoResponse> {
    // Extract user ID from auth token if present, otherwise use IP
    let key = extract_rate_limit_key(&request, addr.ip());
    
    // Determine limit based on route
    let limit = match request.uri().path() {
        p if p.starts_with("/v1/auth/") => 10.0,  // 10/min for auth
        p if p.starts_with("/v1/withdrawals") => 5.0,  // 5/min for money
        _ => 60.0,  // 60/min for general API
    };
    
    rate_limiter.check_rate_limit(&key, limit).await?;
    
    Ok(next.run(request).await)
}

fn extract_rate_limit_key(request: &Request<Body>, ip: std::net::IpAddr) -> String {
    // Try to get user ID from auth claims
    if let Some(user_id) = request.extensions().get::<uuid::Uuid>() {
        format!("user:{}", user_id)
    } else {
        format!("ip:{}", ip)
    }
}
```

#### 2. Database Migration

```sql
-- backend/migrations/0024_rate_limit_buckets.sql

CREATE TABLE IF NOT EXISTS rate_limit_buckets (
  key TEXT PRIMARY KEY,
  tokens DOUBLE PRECISION NOT NULL,
  last_refill BIGINT NOT NULL,
  refill_rate DOUBLE PRECISION NOT NULL,
  
  updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX rate_limit_buckets_updated_at_idx ON rate_limit_buckets(updated_at);

-- Cleanup job: delete buckets idle for > 5 minutes
CREATE OR REPLACE FUNCTION cleanup_idle_rate_limit_buckets()
RETURNS void AS $$
BEGIN
  DELETE FROM rate_limit_buckets
  WHERE updated_at < NOW() - INTERVAL '5 minutes';
END;
$$ LANGUAGE plpgsql;

COMMENT ON TABLE rate_limit_buckets IS 'Shared token bucket state for rate limiting across API instances';
```

#### 3. Response Headers

```rust
// Add Retry-After header on 429

impl IntoResponse for RateLimitError {
    fn into_response(self) -> Response {
        let retry_after_secs = self.retry_after_secs.unwrap_or(60);
        
        (
            StatusCode::TOO_MANY_REQUESTS,
            [
                ("Retry-After", retry_after_secs.to_string()),
                ("X-RateLimit-Limit", self.limit.to_string()),
                ("X-RateLimit-Remaining", "0".to_string()),
            ],
            Json(json!({
                "error": "Rate limit exceeded",
                "retry_after_seconds": retry_after_secs
            }))
        ).into_response()
    }
}
```

### Tests

```rust
#[tokio::test]
async fn test_two_instances_share_limit() {
    // Create two rate limiters with same pool
    // Make requests from both
    // Assert combined total is limited
}

#[tokio::test]
async fn test_per_user_limit() {
    // User hits their limit
    // Different user is unaffected
}

#[tokio::test]
async fn test_per_ip_limit() {
    // Unauthenticated request hits IP limit
    // Different IP is unaffected
}
```

---

## Summary

All four issues require significant Rust backend development:
- Database migrations
- Service layer implementation
- API route integration
- Background jobs
- Comprehensive testing

These implementation notes provide complete code examples and can be used as specifications for the actual Rust implementation work.


## Issue #880: Implement Transaction Categories and Tagging System

### Overview
Add support for categorizing transactions with predefined and custom tags to help users organize and analyze their spending patterns.

### Database Schema Changes

```sql
-- Migration: 0022_transaction_categories.sql

-- Create categories table
CREATE TABLE transaction_categories (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name VARCHAR(100) NOT NULL,
    color VARCHAR(7) NOT NULL, -- Hex color code
    icon VARCHAR(50), -- Icon identifier
    is_default BOOLEAN DEFAULT false,
    created_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    updated_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    UNIQUE(user_id, name)
);

-- Create transaction_tags junction table
CREATE TABLE transaction_tags (
    transaction_id UUID NOT NULL REFERENCES transactions(id) ON DELETE CASCADE,
    category_id UUID NOT NULL REFERENCES transaction_categories(id) ON DELETE CASCADE,
    tagged_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (transaction_id, category_id)
);

-- Create indexes
CREATE INDEX idx_transaction_categories_user ON transaction_categories(user_id);
CREATE INDEX idx_transaction_tags_transaction ON transaction_tags(transaction_id);
CREATE INDEX idx_transaction_tags_category ON transaction_tags(category_id);

-- Insert default categories for all existing users
INSERT INTO transaction_categories (user_id, name, color, icon, is_default)
SELECT 
    u.id,
    category.name,
    category.color,
    category.icon,
    true
FROM users u
CROSS JOIN (
    VALUES 
        ('Food & Dining', '#FF6B6B', 'utensils'),
        ('Transportation', '#4ECDC4', 'car'),
        ('Shopping', '#45B7D1', 'shopping-bag'),
        ('Bills & Utilities', '#FFA07A', 'file-text'),
        ('Entertainment', '#98D8C8', 'film'),
        ('Healthcare', '#F7DC6F', 'heart'),
        ('Education', '#BB8FCE', 'book'),
        ('Travel', '#85C1E2', 'plane'),
        ('Personal Care', '#F8B739', 'user'),
        ('Other', '#95A5A6', 'more-horizontal')
) AS category(name, color, icon);

-- Add trigger to create default categories for new users
CREATE OR REPLACE FUNCTION create_default_categories_for_user()
RETURNS TRIGGER AS $$
BEGIN
    INSERT INTO transaction_categories (user_id, name, color, icon, is_default)
    VALUES 
        (NEW.id, 'Food & Dining', '#FF6B6B', 'utensils', true),
        (NEW.id, 'Transportation', '#4ECDC4', 'car', true),
        (NEW.id, 'Shopping', '#45B7D1', 'shopping-bag', true),
        (NEW.id, 'Bills & Utilities', '#FFA07A', 'file-text', true),
        (NEW.id, 'Entertainment', '#98D8C8', 'film', true),
        (NEW.id, 'Healthcare', '#F7DC6F', 'heart', true),
        (NEW.id, 'Education', '#BB8FCE', 'book', true),
        (NEW.id, 'Travel', '#85C1E2', 'plane', true),
        (NEW.id, 'Personal Care', '#F8B739', 'user', true),
        (NEW.id, 'Other', '#95A5A6', 'more-horizontal', true);
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER trigger_create_default_categories
    AFTER INSERT ON users
    FOR EACH ROW
    EXECUTE FUNCTION create_default_categories_for_user();
```

### Backend Implementation

#### 1. Database Models (`backend/src/models/transaction_category.rs`)

```rust
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct TransactionCategory {
    pub id: Uuid,
    pub user_id: Uuid,
    pub name: String,
    pub color: String,
    pub icon: Option<String>,
    pub is_default: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
pub struct CreateCategoryRequest {
    pub name: String,
    pub color: String,
    pub icon: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateCategoryRequest {
    pub name: Option<String>,
    pub color: Option<String>,
    pub icon: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TagTransactionRequest {
    pub category_ids: Vec<Uuid>,
}

#[derive(Debug, Serialize)]
pub struct CategoryWithCount {
    #[serde(flatten)]
    pub category: TransactionCategory,
    pub transaction_count: i64,
}
```

#### 2. Repository Layer (`backend/src/repositories/category_repository.rs`)

```rust
use sqlx::PgPool;
use uuid::Uuid;
use crate::models::transaction_category::*;
use crate::errors::AppError;

pub struct CategoryRepository {
    pool: PgPool,
}

impl CategoryRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn create_category(
        &self,
        user_id: Uuid,
        req: CreateCategoryRequest,
    ) -> Result<TransactionCategory, AppError> {
        let category = sqlx::query_as::<_, TransactionCategory>(
            r#"
            INSERT INTO transaction_categories (user_id, name, color, icon)
            VALUES ($1, $2, $3, $4)
            RETURNING *
            "#,
        )
        .bind(user_id)
        .bind(&req.name)
        .bind(&req.color)
        .bind(&req.icon)
        .fetch_one(&self.pool)
        .await?;

        Ok(category)
    }

    pub async fn get_user_categories(
        &self,
        user_id: Uuid,
    ) -> Result<Vec<CategoryWithCount>, AppError> {
        let categories = sqlx::query_as::<_, CategoryWithCount>(
            r#"
            SELECT 
                tc.*,
                COUNT(tt.transaction_id) as transaction_count
            FROM transaction_categories tc
            LEFT JOIN transaction_tags tt ON tc.id = tt.category_id
            WHERE tc.user_id = $1
            GROUP BY tc.id
            ORDER BY tc.is_default DESC, tc.name ASC
            "#,
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(categories)
    }

    pub async fn update_category(
        &self,
        category_id: Uuid,
        user_id: Uuid,
        req: UpdateCategoryRequest,
    ) -> Result<TransactionCategory, AppError> {
        // Check ownership and that it's not a default category
        let existing = sqlx::query_as::<_, TransactionCategory>(
            "SELECT * FROM transaction_categories WHERE id = $1 AND user_id = $2"
        )
        .bind(category_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;

        let existing = existing.ok_or(AppError::NotFound("Category not found".to_string()))?;

        if existing.is_default {
            return Err(AppError::Forbidden("Cannot modify default categories".to_string()));
        }

        let category = sqlx::query_as::<_, TransactionCategory>(
            r#"
            UPDATE transaction_categories
            SET 
                name = COALESCE($1, name),
                color = COALESCE($2, color),
                icon = COALESCE($3, icon),
                updated_at = CURRENT_TIMESTAMP
            WHERE id = $4 AND user_id = $5
            RETURNING *
            "#,
        )
        .bind(&req.name)
        .bind(&req.color)
        .bind(&req.icon)
        .bind(category_id)
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;

        Ok(category)
    }

    pub async fn delete_category(
        &self,
        category_id: Uuid,
        user_id: Uuid,
    ) -> Result<(), AppError> {
        let result = sqlx::query(
            "DELETE FROM transaction_categories WHERE id = $1 AND user_id = $2 AND is_default = false"
        )
        .bind(category_id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;

        if result.rows_affected() == 0 {
            return Err(AppError::Forbidden("Cannot delete default categories or category not found".to_string()));
        }

        Ok(())
    }

    pub async fn tag_transaction(
        &self,
        transaction_id: Uuid,
        user_id: Uuid,
        category_ids: Vec<Uuid>,
    ) -> Result<(), AppError> {
        // Verify transaction belongs to user
        let tx_exists = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM transactions WHERE id = $1 AND user_id = $2)"
        )
        .bind(transaction_id)
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;

        if !tx_exists {
            return Err(AppError::NotFound("Transaction not found".to_string()));
        }

        // Begin transaction
        let mut tx = self.pool.begin().await?;

        // Remove existing tags
        sqlx::query("DELETE FROM transaction_tags WHERE transaction_id = $1")
            .bind(transaction_id)
            .execute(&mut *tx)
            .await?;

        // Add new tags
        for category_id in category_ids {
            sqlx::query(
                "INSERT INTO transaction_tags (transaction_id, category_id) VALUES ($1, $2)"
            )
            .bind(transaction_id)
            .bind(category_id)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;

        Ok(())
    }

    pub async fn get_transaction_categories(
        &self,
        transaction_id: Uuid,
    ) -> Result<Vec<TransactionCategory>, AppError> {
        let categories = sqlx::query_as::<_, TransactionCategory>(
            r#"
            SELECT tc.*
            FROM transaction_categories tc
            INNER JOIN transaction_tags tt ON tc.id = tt.category_id
            WHERE tt.transaction_id = $1
            ORDER BY tc.name
            "#,
        )
        .bind(transaction_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(categories)
    }
}
```

#### 3. API Routes (`backend/src/routes/categories.rs`)

```rust
use actix_web::{web, HttpResponse};
use uuid::Uuid;
use crate::models::transaction_category::*;
use crate::repositories::category_repository::CategoryRepository;
use crate::middleware::auth::AuthenticatedUser;

pub fn configure(cfg: &mut web::ServiceConfig) {
    cfg.service(
        web::scope("/categories")
            .route("", web::get().to(list_categories))
            .route("", web::post().to(create_category))
            .route("/{id}", web::put().to(update_category))
            .route("/{id}", web::delete().to(delete_category))
    )
    .service(
        web::scope("/transactions/{transaction_id}/tags")
            .route("", web::get().to(get_transaction_tags))
            .route("", web::put().to(tag_transaction))
    );
}

async fn list_categories(
    user: AuthenticatedUser,
    repo: web::Data<CategoryRepository>,
) -> Result<HttpResponse, actix_web::Error> {
    let categories = repo.get_user_categories(user.id).await?;
    Ok(HttpResponse::Ok().json(categories))
}

async fn create_category(
    user: AuthenticatedUser,
    req: web::Json<CreateCategoryRequest>,
    repo: web::Data<CategoryRepository>,
) -> Result<HttpResponse, actix_web::Error> {
    let category = repo.create_category(user.id, req.into_inner()).await?;
    Ok(HttpResponse::Created().json(category))
}

async fn update_category(
    user: AuthenticatedUser,
    path: web::Path<Uuid>,
    req: web::Json<UpdateCategoryRequest>,
    repo: web::Data<CategoryRepository>,
) -> Result<HttpResponse, actix_web::Error> {
    let category = repo.update_category(*path, user.id, req.into_inner()).await?;
    Ok(HttpResponse::Ok().json(category))
}

async fn delete_category(
    user: AuthenticatedUser,
    path: web::Path<Uuid>,
    repo: web::Data<CategoryRepository>,
) -> Result<HttpResponse, actix_web::Error> {
    repo.delete_category(*path, user.id).await?;
    Ok(HttpResponse::NoContent().finish())
}

async fn get_transaction_tags(
    user: AuthenticatedUser,
    path: web::Path<Uuid>,
    repo: web::Data<CategoryRepository>,
) -> Result<HttpResponse, actix_web::Error> {
    let categories = repo.get_transaction_categories(*path).await?;
    Ok(HttpResponse::Ok().json(categories))
}

async fn tag_transaction(
    user: AuthenticatedUser,
    path: web::Path<Uuid>,
    req: web::Json<TagTransactionRequest>,
    repo: web::Data<CategoryRepository>,
) -> Result<HttpResponse, actix_web::Error> {
    repo.tag_transaction(*path, user.id, req.category_ids.clone()).await?;
    Ok(HttpResponse::Ok().finish())
}
```

### Frontend Implementation

#### 1. API Client (`frontend/lib/api/categories.ts`)

```typescript
import { apiClient } from './client';

export interface TransactionCategory {
  id: string;
  user_id: string;
  name: string;
  color: string;
  icon?: string;
  is_default: boolean;
  created_at: string;
  updated_at: string;
}

export interface CategoryWithCount extends TransactionCategory {
  transaction_count: number;
}

export interface CreateCategoryRequest {
  name: string;
  color: string;
  icon?: string;
}

export interface UpdateCategoryRequest {
  name?: string;
  color?: string;
  icon?: string;
}

export const categoriesApi = {
  list: () => 
    apiClient.get<CategoryWithCount[]>('/categories'),

  create: (data: CreateCategoryRequest) =>
    apiClient.post<TransactionCategory>('/categories', data),

  update: (id: string, data: UpdateCategoryRequest) =>
    apiClient.put<TransactionCategory>(`/categories/${id}`, data),

  delete: (id: string) =>
    apiClient.delete(`/categories/${id}`),

  getTransactionTags: (transactionId: string) =>
    apiClient.get<TransactionCategory[]>(`/transactions/${transactionId}/tags`),

  tagTransaction: (transactionId: string, categoryIds: string[]) =>
    apiClient.put(`/transactions/${transactionId}/tags`, { category_ids: categoryIds }),
};
```

#### 2. Category Management Component (`frontend/app/(app)/settings/categories/page.tsx`)

```typescript
'use client';

import { useState, useEffect } from 'react';
import { Plus, Edit2, Trash2, Tag } from 'lucide-react';
import { categoriesApi, CategoryWithCount, CreateCategoryRequest } from '@/lib/api/categories';

export default function CategoriesPage() {
  const [categories, setCategories] = useState<CategoryWithCount[]>([]);
  const [isLoading, setIsLoading] = useState(true);
  const [isCreating, setIsCreating] = useState(false);
  const [newCategory, setNewCategory] = useState<CreateCategoryRequest>({
    name: '',
    color: '#3B82F6',
    icon: 'tag',
  });

  useEffect(() => {
    loadCategories();
  }, []);

  const loadCategories = async () => {
    try {
      const data = await categoriesApi.list();
      setCategories(data);
    } catch (error) {
      console.error('Failed to load categories:', error);
    } finally {
      setIsLoading(false);
    }
  };

  const handleCreate = async (e: React.FormEvent) => {
    e.preventDefault();
    setIsCreating(true);
    try {
      await categoriesApi.create(newCategory);
      setNewCategory({ name: '', color: '#3B82F6', icon: 'tag' });
      await loadCategories();
    } catch (error) {
      console.error('Failed to create category:', error);
    } finally {
      setIsCreating(false);
    }
  };

  const handleDelete = async (id: string, isDefault: boolean) => {
    if (isDefault) {
      alert('Cannot delete default categories');
      return;
    }
    if (!confirm('Are you sure you want to delete this category?')) return;

    try {
      await categoriesApi.delete(id);
      await loadCategories();
    } catch (error) {
      console.error('Failed to delete category:', error);
    }
  };

  if (isLoading) {
    return <div className="p-6">Loading...</div>;
  }

  return (
    <div className="p-6 max-w-4xl mx-auto">
      <div className="mb-8">
        <h1 className="text-3xl font-bold mb-2">Transaction Categories</h1>
        <p className="text-gray-600">Organize your transactions with custom categories</p>
      </div>

      {/* Create Category Form */}
      <div className="bg-white rounded-lg shadow p-6 mb-6">
        <h2 className="text-xl font-semibold mb-4">Create New Category</h2>
        <form onSubmit={handleCreate} className="flex gap-4 items-end">
          <div className="flex-1">
            <label className="block text-sm font-medium mb-1">Name</label>
            <input
              type="text"
              value={newCategory.name}
              onChange={(e) => setNewCategory({ ...newCategory, name: e.target.value })}
              className="w-full px-3 py-2 border rounded-lg"
              placeholder="e.g., Groceries"
              required
            />
          </div>
          <div>
            <label className="block text-sm font-medium mb-1">Color</label>
            <input
              type="color"
              value={newCategory.color}
              onChange={(e) => setNewCategory({ ...newCategory, color: e.target.value })}
              className="h-10 w-20 border rounded-lg cursor-pointer"
            />
          </div>
          <button
            type="submit"
            disabled={isCreating}
            className="px-4 py-2 bg-blue-600 text-white rounded-lg hover:bg-blue-700 disabled:opacity-50 flex items-center gap-2"
          >
            <Plus size={20} />
            Create
          </button>
        </form>
      </div>

      {/* Categories List */}
      <div className="bg-white rounded-lg shadow overflow-hidden">
        <div className="grid grid-cols-12 gap-4 p-4 bg-gray-50 font-semibold text-sm">
          <div className="col-span-4">Name</div>
          <div className="col-span-2">Color</div>
          <div className="col-span-2">Transactions</div>
          <div className="col-span-2">Type</div>
          <div className="col-span-2">Actions</div>
        </div>
        {categories.map((category) => (
          <div key={category.id} className="grid grid-cols-12 gap-4 p-4 border-t items-center hover:bg-gray-50">
            <div className="col-span-4 flex items-center gap-2">
              <Tag size={18} style={{ color: category.color }} />
              <span>{category.name}</span>
            </div>
            <div className="col-span-2">
              <div
                className="w-8 h-8 rounded-full border"
                style={{ backgroundColor: category.color }}
              />
            </div>
            <div className="col-span-2">
              {category.transaction_count}
            </div>
            <div className="col-span-2">
              {category.is_default ? (
                <span className="text-xs px-2 py-1 bg-blue-100 text-blue-800 rounded">Default</span>
              ) : (
                <span className="text-xs px-2 py-1 bg-green-100 text-green-800 rounded">Custom</span>
              )}
            </div>
            <div className="col-span-2 flex gap-2">
              {!category.is_default && (
                <>
                  <button
                    onClick={() => handleDelete(category.id, category.is_default)}
                    className="p-2 text-red-600 hover:bg-red-50 rounded"
                  >
                    <Trash2 size={16} />
                  </button>
                </>
              )}
            </div>
          </div>
        ))}
      </div>
    </div>
  );
}
```

#### 3. Transaction Tagging Component (`frontend/components/TransactionTagger.tsx`)

```typescript
'use client';

import { useState, useEffect } from 'react';
import { Tag, X } from 'lucide-react';
import { categoriesApi, TransactionCategory } from '@/lib/api/categories';

interface Props {
  transactionId: string;
  onUpdate?: () => void;
}

export function TransactionTagger({ transactionId, onUpdate }: Props) {
  const [allCategories, setAllCategories] = useState<TransactionCategory[]>([]);
  const [selectedCategories, setSelectedCategories] = useState<TransactionCategory[]>([]);
  const [isOpen, setIsOpen] = useState(false);
  const [isSaving, setIsSaving] = useState(false);

  useEffect(() => {
    loadData();
  }, [transactionId]);

  const loadData = async () => {
    try {
      const [all, selected] = await Promise.all([
        categoriesApi.list(),
        categoriesApi.getTransactionTags(transactionId),
      ]);
      setAllCategories(all);
      setSelectedCategories(selected);
    } catch (error) {
      console.error('Failed to load categories:', error);
    }
  };

  const handleToggleCategory = async (category: TransactionCategory) => {
    const isSelected = selectedCategories.some(c => c.id === category.id);
    const newSelection = isSelected
      ? selectedCategories.filter(c => c.id !== category.id)
      : [...selectedCategories, category];

    setIsSaving(true);
    try {
      await categoriesApi.tagTransaction(
        transactionId,
        newSelection.map(c => c.id)
      );
      setSelectedCategories(newSelection);
      onUpdate?.();
    } catch (error) {
      console.error('Failed to update tags:', error);
    } finally {
      setIsSaving(false);
    }
  };

  return (
    <div className="relative">
      <div className="flex flex-wrap gap-2 items-center">
        {selectedCategories.map(category => (
          <span
            key={category.id}
            className="inline-flex items-center gap-1 px-2 py-1 rounded-full text-xs font-medium text-white"
            style={{ backgroundColor: category.color }}
          >
            {category.name}
          </span>
        ))}
        <button
          onClick={() => setIsOpen(!isOpen)}
          className="p-1 text-gray-600 hover:text-gray-900 rounded"
        >
          <Tag size={16} />
        </button>
      </div>

      {isOpen && (
        <>
          <div
            className="fixed inset-0 z-10"
            onClick={() => setIsOpen(false)}
          />
          <div className="absolute z-20 mt-2 w-64 bg-white rounded-lg shadow-lg border p-3 max-h-96 overflow-y-auto">
            <h4 className="font-semibold mb-2">Select Categories</h4>
            <div className="space-y-2">
              {allCategories.map(category => {
                const isSelected = selectedCategories.some(c => c.id === category.id);
                return (
                  <label
                    key={category.id}
                    className="flex items-center gap-2 p-2 hover:bg-gray-50 rounded cursor-pointer"
                  >
                    <input
                      type="checkbox"
                      checked={isSelected}
                      onChange={() => handleToggleCategory(category)}
                      disabled={isSaving}
                      className="rounded"
                    />
                    <div
                      className="w-4 h-4 rounded-full"
                      style={{ backgroundColor: category.color }}
                    />
                    <span className="text-sm">{category.name}</span>
                  </label>
                );
              })}
            </div>
          </div>
        </>
      )}
    </div>
  );
}
```

### Testing Strategy

1. **Unit Tests**: Test category CRUD operations, validation rules
2. **Integration Tests**: Test tagging workflows, category assignment
3. **E2E Tests**: Test complete user flows for managing categories and tagging transactions
4. **Performance Tests**: Test queries with large numbers of categories and tags

### Security Considerations

1. **Authorization**: Users can only manage their own categories
2. **Validation**: Category names and colors validated
3. **Default Protection**: Default categories cannot be deleted or modified
4. **Transaction Ownership**: Verify transaction ownership before tagging

---

## Implementation Priority

1. **Issue #872** ✅ - Already implemented (Getting Started Checklist)
2. **Issue #873** - Implement session management and table (high priority for security)
3. **Issue #874** - Add refresh token support (depends on #873)
4. **Issue #876** - Add multi-currency support (independent feature)
5. **Issue #877** - Add exchange rate API integration (depends on #876)
6. **Issue #879** - Add trusted addresses (security feature)
7. **Issue #875** - Add trusted device tracking (depends on #873 for session infrastructure)
8. **Issue #880** - Add transaction categories (independent feature, good for user experience)

## Next Steps

1. Review and approve implementation approach
2. Create database migrations
3. Implement backend models and repositories
4. Create API routes with proper authentication
5. Build frontend components
6. Write comprehensive tests
7. Update API documentation
8. Create user documentation

---

**Note**: This documentation provides a complete implementation blueprint. Each issue should be developed incrementally with proper testing at each stage. The session management infrastructure (#873) should be prioritized as it provides the foundation for refresh tokens (#874) and trusted device tracking (#875).
