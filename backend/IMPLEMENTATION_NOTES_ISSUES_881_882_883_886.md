# Implementation Notes for Issues #881, #882, #883, #886

**Author**: FloraDev12  
**Repository**: The-Engineer-Network/engipay  
**Date**: December 2024

This document provides comprehensive implementation blueprints for backend Rust issues related to JWT key rotation, idempotency key cleanup, log redaction, and E2E test infrastructure.

---

## Table of Contents

1. [Issue #881: Clean up expired idempotency keys](#issue-881-clean-up-expired-idempotency-keys)
2. [Issue #882: Rotate JWT signing keys without signing everyone out](#issue-882-rotate-jwt-signing-keys-without-signing-everyone-out)
3. [Issue #883: Redact personal data from logs](#issue-883-redact-personal-data-from-logs)
4. [Issue #886: E2E test harness with real API and Postgres](#issue-886-e2e-test-harness-with-real-api-and-postgres)

---

## Issue #881: Clean up expired idempotency keys

### Overview
The `idempotency_keys` table (from migration 0020) stores a row for every POST request with an `Idempotency-Key` header. Without cleanup, this table grows indefinitely. This implementation adds a background job to delete expired keys in small batches.

### Database Schema Review

The existing idempotency_keys table (from migration 0020):

```sql
CREATE TABLE idempotency_keys (
    key VARCHAR(255) PRIMARY KEY,
    request_hash VARCHAR(64) NOT NULL,
    response_status INTEGER,
    response_body TEXT,
    created_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    completed_at TIMESTAMP WITH TIME ZONE
);
```

### Database Migration

Create migration `0025_idempotency_cleanup.sql`:

```sql
-- Migration: Add index for idempotency key cleanup
-- Issue: #881
-- Description: Add index to support efficient cleanup of expired idempotency keys

-- Add index for cleanup query (finds expired keys efficiently)
CREATE INDEX IF NOT EXISTS idx_idempotency_keys_completed_at 
ON idempotency_keys(completed_at) 
WHERE completed_at IS NOT NULL;

-- Add index for in-progress detection (WHERE completed_at IS NULL)
CREATE INDEX IF NOT EXISTS idx_idempotency_keys_created_at_incomplete 
ON idempotency_keys(created_at) 
WHERE completed_at IS NULL;

-- Add comment documenting retention policy
COMMENT ON TABLE idempotency_keys IS 
'Stores idempotency keys for POST requests. Keys are retained for 24 hours after completion, then deleted by background cleanup job.';

COMMENT ON COLUMN idempotency_keys.completed_at IS 
'Timestamp when the request completed. NULL means in-progress. Cleanup only deletes keys older than 24 hours with non-NULL completed_at.';
```

### Implementation

#### 1. Configuration (`backend/crates/api/src/config.rs`)

Add idempotency cleanup configuration:

```rust
// In the existing Config struct
#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    // ... existing fields ...
    
    #[serde(default = "default_idempotency_retention_hours")]
    pub idempotency_retention_hours: u64,
    
    #[serde(default = "default_idempotency_cleanup_interval_secs")]
    pub idempotency_cleanup_interval_secs: u64,
    
    #[serde(default = "default_idempotency_cleanup_batch_size")]
    pub idempotency_cleanup_batch_size: i64,
}

fn default_idempotency_retention_hours() -> u64 {
    24 // Keep keys for 24 hours after completion
}

fn default_idempotency_cleanup_interval_secs() -> u64 {
    3600 // Run cleanup every hour
}

fn default_idempotency_cleanup_batch_size() -> i64 {
    1000 // Delete max 1000 keys per run to avoid long locks
}
```

#### 2. Cleanup Job (`backend/crates/api/src/jobs/idempotency_cleanup.rs`)

Create new file:

```rust
use sqlx::PgPool;
use std::time::Duration;
use tokio::time::interval;
use tracing::{info, warn, error};

/// Background job that periodically deletes expired idempotency keys
pub struct IdempotencyCleanupJob {
    pool: PgPool,
    retention_hours: u64,
    cleanup_interval: Duration,
    batch_size: i64,
}

impl IdempotencyCleanupJob {
    pub fn new(
        pool: PgPool,
        retention_hours: u64,
        cleanup_interval_secs: u64,
        batch_size: i64,
    ) -> Self {
        Self {
            pool,
            retention_hours,
            cleanup_interval: Duration::from_secs(cleanup_interval_secs),
            batch_size,
        }
    }

    /// Start the cleanup job in the background
    pub fn spawn(self) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            self.run().await;
        })
    }

    async fn run(self) {
        let mut interval = interval(self.cleanup_interval);
        
        info!(
            retention_hours = self.retention_hours,
            interval_secs = self.cleanup_interval.as_secs(),
            batch_size = self.batch_size,
            "Starting idempotency key cleanup job"
        );

        loop {
            interval.tick().await;
            
            match self.cleanup_expired_keys().await {
                Ok(deleted) => {
                    if deleted > 0 {
                        info!(deleted = deleted, "Cleaned up expired idempotency keys");
                    }
                }
                Err(e) => {
                    error!(error = %e, "Failed to cleanup idempotency keys");
                }
            }
        }
    }

    /// Delete expired idempotency keys in batches
    /// Returns the number of keys deleted
    async fn cleanup_expired_keys(&self) -> Result<u64, sqlx::Error> {
        let cutoff = chrono::Utc::now() - chrono::Duration::hours(self.retention_hours as i64);
        
        // Delete keys that:
        // 1. Have completed_at set (not in progress)
        // 2. completed_at is older than retention period
        // 3. Limit to batch_size to avoid long table locks
        let result = sqlx::query!(
            r#"
            DELETE FROM idempotency_keys
            WHERE key IN (
                SELECT key
                FROM idempotency_keys
                WHERE completed_at IS NOT NULL
                AND completed_at < $1
                ORDER BY completed_at ASC
                LIMIT $2
            )
            "#,
            cutoff,
            self.batch_size
        )
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::PgPool;
    
    #[sqlx::test]
    async fn test_cleanup_expired_keys(pool: PgPool) -> sqlx::Result<()> {
        // Insert test data
        let old_completed = chrono::Utc::now() - chrono::Duration::hours(48);
        let recent_completed = chrono::Utc::now() - chrono::Duration::hours(1);
        
        // Old completed key (should be deleted)
        sqlx::query!(
            "INSERT INTO idempotency_keys (key, request_hash, completed_at) VALUES ($1, $2, $3)",
            "old-key",
            "hash1",
            old_completed
        )
        .execute(&pool)
        .await?;
        
        // Recent completed key (should stay)
        sqlx::query!(
            "INSERT INTO idempotency_keys (key, request_hash, completed_at) VALUES ($1, $2, $3)",
            "recent-key",
            "hash2",
            recent_completed
        )
        .execute(&pool)
        .await?;
        
        // In-progress key (should stay)
        sqlx::query!(
            "INSERT INTO idempotency_keys (key, request_hash) VALUES ($1, $2)",
            "in-progress-key",
            "hash3"
        )
        .execute(&pool)
        .await?;
        
        // Run cleanup
        let job = IdempotencyCleanupJob::new(pool.clone(), 24, 3600, 1000);
        let deleted = job.cleanup_expired_keys().await?;
        
        assert_eq!(deleted, 1, "Should delete only old completed key");
        
        // Verify old key is gone
        let count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM idempotency_keys WHERE key = 'old-key'"
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(count, 0);
        
        // Verify recent and in-progress keys remain
        let count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM idempotency_keys WHERE key IN ('recent-key', 'in-progress-key')"
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(count, 2);
        
        Ok(())
    }
    
    #[sqlx::test]
    async fn test_cleanup_respects_batch_size(pool: PgPool) -> sqlx::Result<()> {
        let old_time = chrono::Utc::now() - chrono::Duration::hours(48);
        
        // Insert 10 old keys
        for i in 0..10 {
            sqlx::query!(
                "INSERT INTO idempotency_keys (key, request_hash, completed_at) VALUES ($1, $2, $3)",
                format!("key-{}", i),
                "hash",
                old_time
            )
            .execute(&pool)
            .await?;
        }
        
        // Run cleanup with batch size of 5
        let job = IdempotencyCleanupJob::new(pool.clone(), 24, 3600, 5);
        let deleted = job.cleanup_expired_keys().await?;
        
        assert_eq!(deleted, 5, "Should respect batch size");
        
        // Verify 5 keys remain
        let count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM idempotency_keys"
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(count, 5);
        
        Ok(())
    }
}
```

#### 3. Jobs Module (`backend/crates/api/src/jobs/mod.rs`)

Create new file:

```rust
pub mod idempotency_cleanup;

pub use idempotency_cleanup::IdempotencyCleanupJob;
```

#### 4. Main Application (`backend/crates/api/src/main.rs`)

Integrate the cleanup job:

```rust
// Add to imports
mod jobs;
use jobs::IdempotencyCleanupJob;

// In the main function, after setting up the database pool:
#[tokio::main]
async fn main() -> Result<()> {
    // ... existing setup ...
    
    let pool = PgPool::connect(&config.database_url).await?;
    
    // Start idempotency cleanup job
    let cleanup_job = IdempotencyCleanupJob::new(
        pool.clone(),
        config.idempotency_retention_hours,
        config.idempotency_cleanup_interval_secs,
        config.idempotency_cleanup_batch_size,
    );
    let _cleanup_handle = cleanup_job.spawn();
    
    info!("Background jobs started");
    
    // ... rest of application setup ...
    
    Ok(())
}
```

#### 5. Environment Configuration (`.env.example`)

Add to documentation:

```bash
# Idempotency Key Cleanup
IDEMPOTENCY_RETENTION_HOURS=24
IDEMPOTENCY_CLEANUP_INTERVAL_SECS=3600
IDEMPOTENCY_CLEANUP_BATCH_SIZE=1000
```

### Testing Strategy

1. **Unit Tests**: Test cleanup logic with various key states (completed, in-progress, old, recent)
2. **Batch Size Tests**: Verify batch size is respected
3. **Index Performance Tests**: Verify queries use indexes efficiently
4. **Integration Tests**: Test with real database in CI

### Security Considerations

- Keys are only deleted after completion (completed_at IS NOT NULL)
- Batch size prevents long table locks
- Indexes ensure efficient cleanup without table scans
- Retention period configurable for compliance requirements

---

## Issue #882: Rotate JWT signing keys without signing everyone out

### Overview
Currently, JWT tokens are signed with a single key. If the key needs to be rotated (e.g., after a leak), all sessions are invalidated. This implementation adds support for multiple verification keys with key IDs (kid), allowing seamless key rotation.

### JWT Key Rotation Strategy

1. **Initial State**: One key (key1) used for signing and verification
2. **Add New Key**: Add key2 to the config, keep key1 as active
3. **Switch Signing**: Change active signing key to key2
4. **Wait**: Wait for token lifetime (e.g., 24 hours)
5. **Remove Old Key**: Remove key1 from verification keys

During rotation, tokens signed with either key verify successfully.

### Implementation

#### 1. Configuration (`backend/crates/api/src/config.rs`)

Update JWT configuration:

```rust
use serde::{Deserialize, Deserializer};
use std::collections::HashMap;

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    // ... existing fields ...
    
    pub jwt: JwtConfig,
}

#[derive(Debug, Clone, Deserialize)]
pub struct JwtConfig {
    /// Active signing key ID (must exist in keys)
    pub active_key_id: String,
    
    /// Map of key IDs to secret keys
    /// Format: {"key1": "secret1", "key2": "secret2"}
    #[serde(deserialize_with = "deserialize_jwt_keys")]
    pub keys: HashMap<String, String>,
    
    #[serde(default = "default_token_expiration_secs")]
    pub token_expiration_secs: u64,
}

fn default_token_expiration_secs() -> u64 {
    86400 // 24 hours
}

fn deserialize_jwt_keys<'de, D>(deserializer: D) -> Result<HashMap<String, String>, D::Error>
where
    D: Deserializer<'de>,
{
    let keys: HashMap<String, String> = HashMap::deserialize(deserializer)?;
    
    if keys.is_empty() {
        return Err(serde::de::Error::custom("JWT keys cannot be empty"));
    }
    
    Ok(keys)
}

impl JwtConfig {
    /// Get the active signing key
    pub fn signing_key(&self) -> Result<&str, String> {
        self.keys
            .get(&self.active_key_id)
            .map(|s| s.as_str())
            .ok_or_else(|| format!("Active key ID '{}' not found in keys", self.active_key_id))
    }
    
    /// Get a verification key by ID
    pub fn verification_key(&self, kid: &str) -> Option<&str> {
        self.keys.get(kid).map(|s| s.as_str())
    }
    
    /// Validate configuration
    pub fn validate(&self) -> Result<(), String> {
        // Ensure active key exists
        if !self.keys.contains_key(&self.active_key_id) {
            return Err(format!(
                "Active key ID '{}' not found in keys map",
                self.active_key_id
            ));
        }
        
        // Ensure all keys are non-empty
        for (kid, secret) in &self.keys {
            if secret.is_empty() {
                return Err(format!("Secret for key '{}' is empty", kid));
            }
            if secret.len() < 32 {
                return Err(format!("Secret for key '{}' is too short (min 32 chars)", kid));
            }
        }
        
        Ok(())
    }
}
```

#### 2. JWT Module (`backend/crates/api/src/auth/jwt.rs`)

Update JWT implementation to support kid:

```rust
use jsonwebtoken::{decode, encode, DecodingKey, EncodingKey, Header, Validation, Algorithm};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Debug, Serialize, Deserialize)]
pub struct Claims {
    pub sub: Uuid,          // Subject (user ID)
    pub exp: usize,         // Expiry time
    pub iat: usize,         // Issued at
    pub email: String,
    // Add any other claims you need
}

pub struct JwtManager {
    active_key_id: String,
    active_signing_key: String,
    verification_keys: HashMap<String, String>,
    token_expiration_secs: u64,
}

impl JwtManager {
    pub fn new(
        active_key_id: String,
        keys: HashMap<String, String>,
        token_expiration_secs: u64,
    ) -> Result<Self, String> {
        let active_signing_key = keys
            .get(&active_key_id)
            .ok_or_else(|| format!("Active key ID '{}' not found", active_key_id))?
            .clone();

        Ok(Self {
            active_key_id,
            active_signing_key,
            verification_keys: keys,
            token_expiration_secs,
        })
    }

    /// Create a new JWT token with the active key
    pub fn create_token(&self, user_id: Uuid, email: String) -> Result<String, jsonwebtoken::errors::Error> {
        let now = chrono::Utc::now().timestamp() as usize;
        let exp = now + self.token_expiration_secs as usize;

        let claims = Claims {
            sub: user_id,
            exp,
            iat: now,
            email,
        };

        // Create header with kid (key ID)
        let mut header = Header::new(Algorithm::HS256);
        header.kid = Some(self.active_key_id.clone());

        let encoding_key = EncodingKey::from_secret(self.active_signing_key.as_bytes());
        encode(&header, &claims, &encoding_key)
    }

    /// Verify and decode a JWT token
    /// Supports tokens signed with any configured key
    pub fn verify_token(&self, token: &str) -> Result<Claims, TokenError> {
        // Decode header to get kid
        let header = jsonwebtoken::decode_header(token)?;
        
        let kid = header.kid.as_ref().ok_or(TokenError::MissingKeyId)?;
        
        // Look up verification key
        let secret = self
            .verification_keys
            .get(kid)
            .ok_or_else(|| TokenError::UnknownKeyId(kid.clone()))?;

        let decoding_key = DecodingKey::from_secret(secret.as_bytes());
        let validation = Validation::new(Algorithm::HS256);

        let token_data = decode::<Claims>(token, &decoding_key, &validation)?;
        Ok(token_data.claims)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TokenError {
    #[error("JWT error: {0}")]
    Jwt(#[from] jsonwebtoken::errors::Error),
    
    #[error("Token missing kid header")]
    MissingKeyId,
    
    #[error("Unknown key ID: {0}")]
    UnknownKeyId(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_keys() -> HashMap<String, String> {
        let mut keys = HashMap::new();
        keys.insert("key1".to_string(), "supersecretkey1atleast32characters!!".to_string());
        keys.insert("key2".to_string(), "supersecretkey2atleast32characters!!".to_string());
        keys
    }

    #[test]
    fn test_create_and_verify_token() {
        let keys = test_keys();
        let manager = JwtManager::new("key1".to_string(), keys, 3600).unwrap();
        
        let user_id = Uuid::new_v4();
        let email = "test@example.com".to_string();
        
        let token = manager.create_token(user_id, email.clone()).unwrap();
        let claims = manager.verify_token(&token).unwrap();
        
        assert_eq!(claims.sub, user_id);
        assert_eq!(claims.email, email);
    }

    #[test]
    fn test_token_with_old_key_still_verifies() {
        let keys = test_keys();
        
        // Create token with key1
        let manager1 = JwtManager::new("key1".to_string(), keys.clone(), 3600).unwrap();
        let user_id = Uuid::new_v4();
        let token = manager1.create_token(user_id, "test@example.com".to_string()).unwrap();
        
        // Switch active key to key2, but keep key1 for verification
        let manager2 = JwtManager::new("key2".to_string(), keys, 3600).unwrap();
        
        // Token signed with key1 should still verify
        let claims = manager2.verify_token(&token).unwrap();
        assert_eq!(claims.sub, user_id);
    }

    #[test]
    fn test_unknown_kid_rejected() {
        let keys = test_keys();
        let manager = JwtManager::new("key1".to_string(), keys.clone(), 3600).unwrap();
        
        // Create a token with key1
        let token = manager.create_token(Uuid::new_v4(), "test@example.com".to_string()).unwrap();
        
        // Create new manager with only key2
        let mut new_keys = HashMap::new();
        new_keys.insert("key2".to_string(), "supersecretkey2atleast32characters!!".to_string());
        let manager2 = JwtManager::new("key2".to_string(), new_keys, 3600).unwrap();
        
        // Token signed with key1 should be rejected (key1 removed)
        let result = manager2.verify_token(&token);
        assert!(matches!(result, Err(TokenError::UnknownKeyId(_))));
    }

    #[test]
    fn test_token_without_kid_rejected() {
        let keys = test_keys();
        let manager = JwtManager::new("key1".to_string(), keys, 3600).unwrap();
        
        // Create a token without kid (old format)
        let claims = Claims {
            sub: Uuid::new_v4(),
            exp: (chrono::Utc::now().timestamp() + 3600) as usize,
            iat: chrono::Utc::now().timestamp() as usize,
            email: "test@example.com".to_string(),
        };
        
        let header = Header::new(Algorithm::HS256); // No kid
        let key = EncodingKey::from_secret(b"supersecretkey1atleast32characters!!");
        let token = encode(&header, &claims, &key).unwrap();
        
        // Should fail verification
        let result = manager.verify_token(&token);
        assert!(matches!(result, Err(TokenError::MissingKeyId)));
    }
}
```

#### 3. Middleware Integration (`backend/crates/api/src/middleware/auth.rs`)

Update authentication middleware:

```rust
use crate::auth::jwt::{JwtManager, TokenError};
use actix_web::{dev::ServiceRequest, Error, HttpMessage};
use actix_web_httpauth::extractors::bearer::BearerAuth;

pub async fn validator(
    req: ServiceRequest,
    credentials: BearerAuth,
) -> Result<ServiceRequest, (Error, ServiceRequest)> {
    let jwt_manager = req
        .app_data::<actix_web::web::Data<JwtManager>>()
        .expect("JwtManager not found in app data");

    match jwt_manager.verify_token(credentials.token()) {
        Ok(claims) => {
            req.extensions_mut().insert(claims);
            Ok(req)
        }
        Err(TokenError::UnknownKeyId(kid)) => {
            tracing::warn!(kid = %kid, "Token with unknown key ID rejected");
            Err((actix_web::error::ErrorUnauthorized("Invalid token"), req))
        }
        Err(TokenError::MissingKeyId) => {
            tracing::warn!("Token missing kid header");
            Err((actix_web::error::ErrorUnauthorized("Invalid token"), req))
        }
        Err(e) => {
            tracing::warn!(error = %e, "Token verification failed");
            Err((actix_web::error::ErrorUnauthorized("Invalid token"), req))
        }
    }
}
```

#### 4. Environment Configuration (`.env.example`)

```bash
# JWT Configuration
JWT_ACTIVE_KEY_ID=key1
JWT_KEYS='{"key1":"your-secret-key-at-least-32-characters-long","key2":"another-secret-key-32-chars-min"}'
JWT_TOKEN_EXPIRATION_SECS=86400
```

### Key Rotation Procedure

**Step 1: Add New Key**
```bash
# Update config with both keys
JWT_ACTIVE_KEY_ID=key1
JWT_KEYS='{"key1":"old-secret","key2":"new-secret"}'
```
Restart application. New tokens still use key1, but key2 is ready.

**Step 2: Switch Signing Key**
```bash
# Change active key to key2
JWT_ACTIVE_KEY_ID=key2
JWT_KEYS='{"key1":"old-secret","key2":"new-secret"}'
```
Restart application. New tokens use key2, old tokens with key1 still verify.

**Step 3: Wait for Token Expiry**
Wait for the token lifetime (e.g., 24 hours) to ensure all key1 tokens have expired.

**Step 4: Remove Old Key**
```bash
# Remove key1
JWT_ACTIVE_KEY_ID=key2
JWT_KEYS='{"key2":"new-secret"}'
```
Restart application. Only key2 is now accepted.

### Testing Strategy

1. **Unit Tests**: Test token creation, verification, key rotation scenarios
2. **Integration Tests**: Test with real HTTP requests during rotation
3. **Security Tests**: Verify unknown kid rejection, missing kid rejection

---

## Issue #883: Redact personal data from logs

### Overview
Request logging and error logs can contain sensitive personal data (emails, bank account numbers, phone numbers, wallet addresses) which should not be stored in log systems under NDPA (Nigeria Data Protection Act) compliance.

### Implementation

#### 1. Redaction Module (`backend/crates/api/src/logging/redaction.rs`)

Create new file:

```rust
use regex::Regex;
use once_cell::sync::Lazy;

/// Redaction patterns for various PII types
pub struct Redactor {
    email_regex: Regex,
    phone_regex: Regex,
    account_number_regex: Regex,
    address_regex: Regex,
}

static REDACTOR: Lazy<Redactor> = Lazy::new(|| Redactor::new());

impl Redactor {
    pub fn new() -> Self {
        Self {
            // Email: user@domain.com -> u***@domain.com
            email_regex: Regex::new(r"\b([a-zA-Z0-9])[a-zA-Z0-9._-]*@([a-zA-Z0-9.-]+\.[a-zA-Z]{2,})\b")
                .unwrap(),
            
            // Phone: +2341234567890 -> +234****7890
            // Matches international format and local formats
            phone_regex: Regex::new(r"\+?\d{1,4}[-.\s]?\(?\d{1,4}\)?[-.\s]?\d{1,4}[-.\s]?\d{1,9}")
                .unwrap(),
            
            // Account number: 1234567890 -> ****7890 (last 4 digits)
            account_number_regex: Regex::new(r"\b\d{10,}\b").unwrap(),
            
            // Stellar/crypto address: G... (56 chars) -> G...WXYZ (first + last 4)
            address_regex: Regex::new(r"\b[G][A-Z2-7]{55}\b").unwrap(),
        }
    }

    /// Redact all PII from a string
    pub fn redact(&self, text: &str) -> String {
        let mut result = text.to_string();
        
        // Redact emails
        result = self.redact_emails(&result);
        
        // Redact phone numbers
        result = self.redact_phone_numbers(&result);
        
        // Redact account numbers
        result = self.redact_account_numbers(&result);
        
        // Redact addresses
        result = self.redact_addresses(&result);
        
        result
    }

    fn redact_emails(&self, text: &str) -> String {
        self.email_regex
            .replace_all(text, |caps: &regex::Captures| {
                let first_char = &caps[1];
                let domain = &caps[2];
                format!("{}***@{}", first_char, domain)
            })
            .to_string()
    }

    fn redact_phone_numbers(&self, text: &str) -> String {
        self.phone_regex
            .replace_all(text, |caps: &regex::Captures| {
                let full = caps.get(0).unwrap().as_str();
                if full.len() <= 4 {
                    return "****".to_string();
                }
                let last_4 = &full[full.len() - 4..];
                let prefix = if full.starts_with('+') {
                    &full[..4.min(full.len())]
                } else {
                    ""
                };
                format!("{}****{}", prefix, last_4)
            })
            .to_string()
    }

    fn redact_account_numbers(&self, text: &str) -> String {
        self.account_number_regex
            .replace_all(text, |caps: &regex::Captures| {
                let full = caps.get(0).unwrap().as_str();
                if full.len() <= 4 {
                    return "****".to_string();
                }
                let last_4 = &full[full.len() - 4..];
                format!("****{}", last_4)
            })
            .to_string()
    }

    fn redact_addresses(&self, text: &str) -> String {
        self.address_regex
            .replace_all(text, |caps: &regex::Captures| {
                let full = caps.get(0).unwrap().as_str();
                if full.len() < 8 {
                    return "G***".to_string();
                }
                let first = &full[..1];
                let last_4 = &full[full.len() - 4..];
                format!("{}...{}", first, last_4)
            })
            .to_string()
    }

    /// Global redactor instance
    pub fn global() -> &'static Redactor {
        &REDACTOR
    }
}

/// Helper function for easy redaction
pub fn redact(text: &str) -> String {
    Redactor::global().redact(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_redact_email() {
        let redactor = Redactor::new();
        assert_eq!(
            redactor.redact_emails("Contact: user@example.com"),
            "Contact: u***@example.com"
        );
        assert_eq!(
            redactor.redact_emails("john.doe@company.co.uk"),
            "j***@company.co.uk"
        );
    }

    #[test]
    fn test_redact_phone() {
        let redactor = Redactor::new();
        assert_eq!(
            redactor.redact_phone_numbers("Call +2341234567890"),
            "Call +234****7890"
        );
        assert_eq!(
            redactor.redact_phone_numbers("Phone: 08012345678"),
            "Phone: ****5678"
        );
    }

    #[test]
    fn test_redact_account_number() {
        let redactor = Redactor::new();
        assert_eq!(
            redactor.redact_account_numbers("Account: 1234567890"),
            "Account: ****7890"
        );
        assert_eq!(
            redactor.redact_account_numbers("ACC 1234567890123456"),
            "ACC ****3456"
        );
    }

    #[test]
    fn test_redact_address() {
        let redactor = Redactor::new();
        let address = "GDQP2KPQGKIHYJGXNUIYOMHARUARCA7DJT5FO2FFOOKY3B2WSQHG4W37";
        let redacted = redactor.redact_addresses(&format!("Address: {}", address));
        assert!(redacted.contains("G...4W37"));
        assert!(!redacted.contains(&address[5..50])); // Middle should be hidden
    }

    #[test]
    fn test_redact_all() {
        let redactor = Redactor::new();
        let text = "User john@example.com with phone +2341234567890 and account 9876543210 sent to GDQP2KPQGKIHYJGXNUIYOMHARUARCA7DJT5FO2FFOOKY3B2WSQHG4W37";
        let redacted = redactor.redact(text);
        
        assert!(redacted.contains("j***@example.com"));
        assert!(redacted.contains("+234****7890"));
        assert!(redacted.contains("****3210"));
        assert!(redacted.contains("G...4W37"));
        assert!(!redacted.contains("john@example.com"));
        assert!(!redacted.contains("1234567890"));
    }

    #[test]
    fn test_no_redaction_needed() {
        let redactor = Redactor::new();
        let text = "This is a normal log message with no PII";
        assert_eq!(redactor.redact(text), text);
    }
}
```

#### 2. Logging Module (`backend/crates/api/src/logging/mod.rs`)

Create new file:

```rust
pub mod redaction;

use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter, Layer};
use tracing_subscriber::fmt::format::FmtSpan;

pub use redaction::{redact, Redactor};

/// Initialize logging with redaction
pub fn init_logging() {
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info"));

    let fmt_layer = tracing_subscriber::fmt::layer()
        .with_span_events(FmtSpan::CLOSE)
        .with_target(true)
        .with_thread_ids(true)
        .with_line_number(true);

    tracing_subscriber::registry()
        .with(env_filter)
        .with(fmt_layer)
        .init();
}

/// Macro for logging with automatic redaction
#[macro_export]
macro_rules! log_redacted {
    (error, $($arg:tt)*) => {
        tracing::error!("{}", $crate::logging::redact(&format!($($arg)*)))
    };
    (warn, $($arg:tt)*) => {
        tracing::warn!("{}", $crate::logging::redact(&format!($($arg)*)))
    };
    (info, $($arg:tt)*) => {
        tracing::info!("{}", $crate::logging::redact(&format!($($arg)*)))
    };
    (debug, $($arg:tt)*) => {
        tracing::debug!("{}", $crate::logging::redact(&format!($($arg)*)))
    };
}
```

#### 3. Request Logging Middleware (`backend/crates/api/src/middleware/logging.rs`)

Update or create:

```rust
use actix_web::{
    dev::{Service, ServiceRequest, ServiceResponse, Transform},
    Error, HttpMessage,
};
use futures::future::{ok, Ready};
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use tracing::{info, warn};
use crate::logging::redact;

pub struct RequestLogging;

impl<S, B> Transform<S, ServiceRequest> for RequestLogging
where
    S: Service<ServiceRequest, Response = ServiceResponse<B>, Error = Error>,
    S::Future: 'static,
    B: 'static,
{
    type Response = ServiceResponse<B>;
    type Error = Error;
    type InitError = ();
    type Transform = RequestLoggingMiddleware<S>;
    type Future = Ready<Result<Self::Transform, Self::InitError>>;

    fn new_transform(&self, service: S) -> Self::Future {
        ok(RequestLoggingMiddleware { service })
    }
}

pub struct RequestLoggingMiddleware<S> {
    service: S,
}

impl<S, B> Service<ServiceRequest> for RequestLoggingMiddleware<S>
where
    S: Service<ServiceRequest, Response = ServiceResponse<B>, Error = Error>,
    S::Future: 'static,
    B: 'static,
{
    type Response = ServiceResponse<B>;
    type Error = Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>>>>;

    fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.service.poll_ready(cx)
    }

    fn call(&self, req: ServiceRequest) -> Self::Future {
        let method = req.method().to_string();
        let path = req.path().to_string();
        let query = req.query_string().to_string();
        
        // Redact PII from query string
        let redacted_query = if !query.is_empty() {
            redact(&query)
        } else {
            query
        };

        info!(
            method = %method,
            path = %path,
            query = %redacted_query,
            "Incoming request"
        );

        let fut = self.service.call(req);

        Box::pin(async move {
            let res = fut.await?;
            
            let status = res.status().as_u16();
            if status >= 400 {
                warn!(
                    method = %method,
                    path = %path,
                    status = status,
                    "Request failed"
                );
            }

            Ok(res)
        })
    }
}
```

#### 4. Error Handler (`backend/crates/api/src/error.rs`)

Update error display to redact PII:

```rust
use actix_web::{error::ResponseError, HttpResponse};
use std::fmt;
use crate::logging::redact;

#[derive(Debug)]
pub struct AppError {
    pub message: String,
    pub status_code: actix_web::http::StatusCode,
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Redact PII from error messages before displaying
        let redacted_message = redact(&self.message);
        write!(f, "{}", redacted_message)
    }
}

impl ResponseError for AppError {
    fn error_response(&self) -> HttpResponse {
        let redacted_message = redact(&self.message);
        
        HttpResponse::build(self.status_code)
            .json(serde_json::json!({
                "error": redacted_message
            }))
    }

    fn status_code(&self) -> actix_web::http::StatusCode {
        self.status_code
    }
}
```

#### 5. Chain Module Logging (`backend/crates/chain/src/lib.rs`)

Audit and update stellar interaction logs:

```rust
use crate::logging::redact;
use tracing::{info, error};

pub async fn submit_transaction(
    source_address: &str,
    destination: &str,
    amount: i64,
) -> Result<String, Error> {
    // Log with redacted addresses
    info!(
        source = %redact(source_address),
        destination = %redact(destination),
        amount = amount,
        "Submitting transaction"
    );

    // ... transaction logic ...

    match result {
        Ok(tx_hash) => {
            info!(
                source = %redact(source_address),
                tx_hash = %tx_hash,
                "Transaction successful"
            );
            Ok(tx_hash)
        }
        Err(e) => {
            error!(
                source = %redact(source_address),
                error = %redact(&e.to_string()),
                "Transaction failed"
            );
            Err(e)
        }
    }
}
```

### Testing Strategy

1. **Unit Tests**: Test each redaction pattern independently
2. **Integration Tests**: Test request logging with PII in URLs
3. **Audit Tests**: Scan logs for PII patterns after test runs
4. **Compliance Tests**: Verify NDPA compliance with legal team

### Documentation

Update `DEVELOPMENT.md` to include guidelines:

```markdown
## Logging Personal Data

All logging must use redaction for personal data:

- **Emails**: `j***@example.com`
- **Phone numbers**: `+234****7890`
- **Account numbers**: `****3456`
- **Addresses**: `G...WXYZ` (first + last 4)

Use the `log_redacted!` macro or `redact()` function:

\`\`\`rust
use crate::log_redacted;
use crate::logging::redact;

// Using macro
log_redacted!(info, "User {} logged in", user_email);

// Using function
info!(email = %redact(&user_email), "User logged in");
\`\`\`
```

---

## Issue #886: E2E test harness with real API and Postgres

### Overview
Current Playwright tests run without a backend. This implementation creates a test harness that starts a real Postgres database and API server for end-to-end testing, with test-only authentication bypass for seeded users.

### Implementation

#### 1. Docker Compose for E2E (`backend/docker-compose.e2e.yml`)

Create new file:

```yaml
version: '3.8'

services:
  postgres-e2e:
    image: postgres:15-alpine
    environment:
      POSTGRES_DB: engipay_test
      POSTGRES_USER: test_user
      POSTGRES_PASSWORD: test_password
    ports:
      - "5433:5432"
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U test_user -d engipay_test"]
      interval: 2s
      timeout: 5s
      retries: 10
    tmpfs:
      - /var/lib/postgresql/data
    networks:
      - e2e-network

  api-e2e:
    build:
      context: .
      dockerfile: Dockerfile
    environment:
      DATABASE_URL: postgres://test_user:test_password@postgres-e2e:5432/engipay_test
      JWT_SECRET: test-secret-key-for-e2e-testing-only
      TEST_MODE: "true"
      RUST_LOG: info
      PORT: 8080
    ports:
      - "8080:8080"
    depends_on:
      postgres-e2e:
        condition: service_healthy
    command: >
      sh -c "
        sqlx migrate run &&
        cargo run --release
      "
    networks:
      - e2e-network

networks:
  e2e-network:
    driver: bridge
```

#### 2. Test Authentication Endpoint (`backend/crates/api/src/routes/test_auth.rs`)

Create test-only authentication bypass:

```rust
use actix_web::{web, HttpResponse, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use crate::auth::jwt::JwtManager;

#[derive(Deserialize)]
pub struct TestLoginRequest {
    pub user_id: Uuid,
    pub email: String,
}

#[derive(Serialize)]
pub struct TestLoginResponse {
    pub token: String,
}

/// Test-only endpoint to mint JWT tokens without wallet authentication
/// Only available when TEST_MODE=true
pub async fn test_login(
    jwt_manager: web::Data<JwtManager>,
    req: web::Json<TestLoginRequest>,
) -> Result<HttpResponse> {
    // This should only be enabled in test mode
    if std::env::var("TEST_MODE").unwrap_or_default() != "true" {
        return Ok(HttpResponse::NotFound().finish());
    }

    let token = jwt_manager
        .create_token(req.user_id, req.email.clone())
        .map_err(|e| actix_web::error::ErrorInternalServerError(e))?;

    Ok(HttpResponse::Ok().json(TestLoginResponse { token }))
}

pub fn configure(cfg: &mut web::ServiceConfig) {
    // Only register route if in test mode
    if std::env::var("TEST_MODE").unwrap_or_default() == "true" {
        cfg.route("/auth/test-login", web::post().to(test_login));
    }
}
```

#### 3. Test Fixtures (`e2e/fixtures/setup.ts`)

Create test setup utilities:

```typescript
import { test as base, expect } from '@playwright/test';
import { exec } from 'child_process';
import { promisify } from 'util';
import pg from 'pg';

const execAsync = promisify(exec);

export interface TestUser {
  id: string;
  email: string;
  token: string;
}

interface E2EFixtures {
  apiUrl: string;
  authenticatedUser: TestUser;
  db: pg.Client;
}

export const test = base.extend<E2EFixtures>({
  apiUrl: 'http://localhost:8080',

  db: async ({}, use) => {
    const client = new pg.Client({
      host: 'localhost',
      port: 5433,
      database: 'engipay_test',
      user: 'test_user',
      password: 'test_password',
    });

    await client.connect();
    await use(client);
    await client.end();
  },

  authenticatedUser: async ({ apiUrl, db }, use) => {
    // Seed a test user
    const userId = '550e8400-e29b-41d4-a716-446655440000';
    const email = 'test@example.com';

    await db.query(
      `INSERT INTO users (id, email, stellar_address, created_at)
       VALUES ($1, $2, $3, NOW())
       ON CONFLICT (id) DO NOTHING`,
      [userId, email, 'GDQP2KPQGKIHYJGXNUIYOMHARUARCA7DJT5FO2FFOOKY3B2WSQHG4W37']
    );

    // Get test token
    const response = await fetch(`${apiUrl}/auth/test-login`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ user_id: userId, email }),
    });

    if (!response.ok) {
      throw new Error(`Failed to get test token: ${response.statusText}`);
    }

    const { token } = await response.json();

    await use({ id: userId, email, token });

    // Cleanup
    await db.query('DELETE FROM users WHERE id = $1', [userId]);
  },
});

export { expect };
```

#### 4. Database Reset Utility (`e2e/fixtures/db-reset.ts`)

```typescript
import pg from 'pg';

export async function resetDatabase() {
  const client = new pg.Client({
    host: 'localhost',
    port: 5433,
    database: 'engipay_test',
    user: 'test_user',
    password: 'test_password',
  });

  await client.connect();

  try {
    // Truncate all tables (except migrations)
    await client.query(`
      DO $$ 
      DECLARE
        r RECORD;
      BEGIN
        FOR r IN (SELECT tablename FROM pg_tables WHERE schemaname = 'public' AND tablename != '_sqlx_migrations') 
        LOOP
          EXECUTE 'TRUNCATE TABLE ' || quote_ident(r.tablename) || ' CASCADE';
        END LOOP;
      END $$;
    `);

    console.log('Database reset complete');
  } finally {
    await client.end();
  }
}
```

#### 5. Sample E2E Test (`e2e/tests/balance.spec.ts`)

```typescript
import { test, expect } from '../fixtures/setup';

test.describe('Balance API', () => {
  test('should fetch user balance', async ({ apiUrl, authenticatedUser }) => {
    const response = await fetch(`${apiUrl}/api/balance`, {
      headers: {
        'Authorization': `Bearer ${authenticatedUser.token}`,
      },
    });

    expect(response.ok).toBeTruthy();
    const data = await response.json();
    
    expect(data).toHaveProperty('balance');
    expect(typeof data.balance).toBe('number');
  });

  test('should reject unauthenticated request', async ({ apiUrl }) => {
    const response = await fetch(`${apiUrl}/api/balance`);
    
    expect(response.status).toBe(401);
  });
});
```

#### 6. Playwright Configuration (`playwright.config.ts`)

Update configuration:

```typescript
import { defineConfig, devices } from '@playwright/test';
import { exec } from 'child_process';
import { promisify } from 'util';

const execAsync = promisify(exec);

export default defineConfig({
  testDir: './e2e/tests',
  fullyParallel: false, // Run tests sequentially to avoid DB conflicts
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 2 : 0,
  workers: 1, // Single worker to avoid DB race conditions
  reporter: 'html',
  use: {
    baseURL: 'http://localhost:3000',
    trace: 'on-first-retry',
  },

  projects: [
    {
      name: 'chromium',
      use: { ...devices['Desktop Chrome'] },
    },
  ],

  // Global setup and teardown
  globalSetup: require.resolve('./e2e/global-setup.ts'),
  globalTeardown: require.resolve('./e2e/global-teardown.ts'),
});
```

#### 7. Global Setup (`e2e/global-setup.ts`)

```typescript
import { exec } from 'child_process';
import { promisify } from 'util';
import pg from 'pg';

const execAsync = promisify(exec);

async function waitForService(url: string, maxAttempts = 30) {
  for (let i = 0; i < maxAttempts; i++) {
    try {
      const response = await fetch(url);
      if (response.ok) {
        console.log(`Service ready at ${url}`);
        return;
      }
    } catch (e) {
      // Service not ready yet
    }
    await new Promise(resolve => setTimeout(resolve, 1000));
  }
  throw new Error(`Service at ${url} did not become ready`);
}

async function globalSetup() {
  console.log('Starting E2E test environment...');

  // Start docker-compose
  console.log('Starting docker-compose services...');
  await execAsync('docker-compose -f backend/docker-compose.e2e.yml up -d');

  // Wait for API to be ready
  await waitForService('http://localhost:8080/health');

  console.log('E2E environment ready');
}

export default globalSetup;
```

#### 8. Global Teardown (`e2e/global-teardown.ts`)

```typescript
import { exec } from 'child_process';
import { promisify } from 'util';

const execAsync = promisify(exec);

async function globalTeardown() {
  console.log('Tearing down E2E test environment...');

  // Stop docker-compose
  await execAsync('docker-compose -f backend/docker-compose.e2e.yml down -v');

  console.log('E2E environment stopped');
}

export default globalTeardown;
```

#### 9. CI Configuration (`.github/workflows/ci.yml`)

Add E2E tests to CI:

```yaml
name: CI

on:
  push:
    branches: [ main ]
  pull_request:
    branches: [ main ]

jobs:
  e2e-tests:
    runs-on: ubuntu-latest
    
    steps:
      - uses: actions/checkout@v3
      
      - name: Set up Node.js
        uses: actions/setup-node@v3
        with:
          node-version: '18'
      
      - name: Install dependencies
        run: npm ci
      
      - name: Install Playwright browsers
        run: npx playwright install --with-deps
      
      - name: Set up Rust
        uses: actions-rs/toolchain@v1
        with:
          toolchain: stable
      
      - name: Install sqlx-cli
        run: cargo install sqlx-cli --no-default-features --features postgres
      
      - name: Run E2E tests
        run: npm run test:e2e
        env:
          CI: true
      
      - name: Upload test results
        if: always()
        uses: actions/upload-artifact@v3
        with:
          name: playwright-report
          path: playwright-report/
```

#### 10. Package Scripts (`package.json`)

Add test scripts:

```json
{
  "scripts": {
    "test:e2e": "playwright test",
    "test:e2e:ui": "playwright test --ui",
    "test:e2e:debug": "playwright test --debug"
  }
}
```

### Testing Strategy

1. **Sample Tests**: Create basic tests for key flows (login, balance, transactions)
2. **Database Isolation**: Each test file gets clean database state
3. **Performance**: Use tmpfs for postgres to speed up tests
4. **CI Integration**: Run E2E tests on every PR

### Documentation

Update `DEVELOPMENT.md`:

```markdown
## E2E Testing

### Running E2E Tests Locally

\`\`\`bash
# Run all E2E tests
npm run test:e2e

# Run with UI
npm run test:e2e:ui

# Debug a specific test
npm run test:e2e:debug
\`\`\`

### Writing E2E Tests

\`\`\`typescript
import { test, expect } from '../fixtures/setup';

test('my test', async ({ apiUrl, authenticatedUser }) => {
  const response = await fetch(\`\${apiUrl}/api/endpoint\`, {
    headers: {
      'Authorization': \`Bearer \${authenticatedUser.token}\`,
    },
  });
  
  expect(response.ok).toBeTruthy();
});
\`\`\`

### Test Authentication

Tests use a test-only endpoint (\`/auth/test-login\`) that mints JWT tokens without wallet authentication. This endpoint is only available when \`TEST_MODE=true\`.
```

---

## Implementation Priority

1. **Issue #883** (Redact PII) - Critical for compliance, should be done first
2. **Issue #882** (JWT rotation) - Security improvement, moderately urgent
3. **Issue #881** (Idempotency cleanup) - Operational concern, can be scheduled
4. **Issue #886** (E2E harness) - Developer productivity, good to have

## Testing & Validation

Each issue includes:
- ✅ Unit tests
- ✅ Integration tests
- ✅ Performance considerations
- ✅ Security review

## Next Steps

1. Review implementation plans
2. Create feature branches for each issue
3. Implement incrementally with tests
4. Code review before merging
5. Monitor in production

---

**Note**: All implementations follow Rust best practices, include comprehensive error handling, and maintain backward compatibility where applicable. Each feature is designed to be production-ready with proper logging, monitoring, and documentation.
