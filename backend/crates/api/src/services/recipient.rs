//! Recipient resolution for internal transfers.
//!
//! A transfer recipient can be identified by a tag (`@alice`), an email
//! address, or an EVM/Stellar wallet address. This module resolves any of
//! those identifier formats to a canonical [`UserId`].

use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::sync::Mutex;
use uuid::Uuid;

/// Canonical identifier of a user within the platform.
pub type UserId = Uuid;

const LOOKUP_BUCKET_CAPACITY: u8 = 5;
const LOOKUP_REFILL_INTERVAL: Duration = Duration::from_secs(12);
const LOOKUP_BUCKET_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_LOOKUP_BUCKETS: usize = 10_000;

#[derive(Debug)]
struct LookupBucket {
    tokens: u8,
    last_refill: Instant,
    last_activity: Instant,
    last_warning: Option<Instant>,
}

#[derive(Default)]
struct RecipientLookupLimiter {
    buckets: Mutex<HashMap<UserId, LookupBucket>>,
}

impl RecipientLookupLimiter {
    async fn check(&self, user_id: UserId) -> Result<(), RecipientError> {
        self.check_at(user_id, Instant::now()).await
    }

    async fn check_at(&self, user_id: UserId, now: Instant) -> Result<(), RecipientError> {
        let mut buckets = self.buckets.lock().await;

        if buckets.len() >= MAX_LOOKUP_BUCKETS {
            buckets.retain(|_, bucket| {
                now.duration_since(bucket.last_activity) < LOOKUP_BUCKET_IDLE_TIMEOUT
            });
        }

        if !buckets.contains_key(&user_id) && buckets.len() >= MAX_LOOKUP_BUCKETS {
            tracing::warn!("recipient lookup limiter reached capacity");
            return Err(RecipientError::RateLimited);
        }

        let bucket = buckets.entry(user_id).or_insert_with(|| LookupBucket {
            tokens: LOOKUP_BUCKET_CAPACITY,
            last_refill: now,
            last_activity: now,
            last_warning: None,
        });

        let refills =
            now.duration_since(bucket.last_refill).as_secs() / LOOKUP_REFILL_INTERVAL.as_secs();
        if refills > 0 {
            let refilled_tokens = u8::try_from(refills).unwrap_or(u8::MAX);
            bucket.tokens = bucket
                .tokens
                .saturating_add(refilled_tokens)
                .min(LOOKUP_BUCKET_CAPACITY);
            bucket.last_refill +=
                Duration::from_secs(refills.saturating_mul(LOOKUP_REFILL_INTERVAL.as_secs()));
        }
        bucket.last_activity = now;

        if bucket.tokens == 0 {
            if bucket
                .last_warning
                .is_none_or(|last| now.duration_since(last) >= LOOKUP_BUCKET_IDLE_TIMEOUT)
            {
                tracing::warn!(user_id = %user_id, "recipient lookup rate limit exceeded");
                bucket.last_warning = Some(now);
            }
            return Err(RecipientError::RateLimited);
        }

        if bucket.tokens == LOOKUP_BUCKET_CAPACITY {
            bucket.last_refill = now;
        }
        bucket.tokens = bucket.tokens.saturating_sub(1);
        Ok(())
    }
}

static RECIPIENT_LOOKUP_LIMITER: LazyLock<RecipientLookupLimiter> =
    LazyLock::new(RecipientLookupLimiter::default);

/// Errors that can occur while resolving a transfer recipient.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum RecipientError {
    /// The provided input was empty or otherwise malformed.
    #[error("recipient identifier is empty")]
    EmptyInput,
    /// The input did not match any known tag, email, or wallet address.
    #[error("recipient not found")]
    NotFound,
    /// The account exists but is blocked from receiving transfers.
    #[error("recipient not found")]
    Blocked,
    /// The caller exceeded the per-user recipient lookup limit.
    #[error("recipient lookup rate limit exceeded")]
    RateLimited,
    /// The underlying database query failed.
    #[error("recipient lookup failed: {0}")]
    Database(String),
}

/// Apply the per-user recipient lookup limit: five burst lookups, replenished
/// at one lookup every twelve seconds.
pub async fn check_lookup_rate_limit(user_id: UserId) -> Result<(), RecipientError> {
    RECIPIENT_LOOKUP_LIMITER.check(user_id).await
}

/// Resolve a transfer recipient from a tag, email, or wallet address.
///
/// The identifier format is detected from the input:
/// - `@alice` is treated as a tag and looked up in `user_profiles`.
/// - `alice@example.com` is treated as an email and looked up in `user_profiles`.
/// - anything else is treated as an EVM/Stellar wallet address and looked up
///   in `users`.
///
/// Returns [`RecipientError::NotFound`] when no matching user exists.
pub async fn resolve_recipient(pool: &PgPool, input: &str) -> Result<UserId, RecipientError> {
    let input = input.trim();
    if input.is_empty() {
        return Err(RecipientError::EmptyInput);
    }

    let result = if let Some(tag) = input.strip_prefix('@') {
        if tag.is_empty() {
            return Err(RecipientError::EmptyInput);
        }
        sqlx::query_as::<_, (UserId, bool)>(
            "SELECT id, frozen FROM user_profiles WHERE tag = $1 LIMIT 1",
        )
        .bind(tag)
        .fetch_optional(pool)
        .await
    } else if input.contains('@') {
        sqlx::query_as::<_, (UserId, bool)>(
            "SELECT id, frozen FROM user_profiles WHERE email = $1 LIMIT 1",
        )
        .bind(input)
        .fetch_optional(pool)
        .await
    } else {
        sqlx::query_as::<_, (UserId, bool)>(
            "SELECT u.id, COALESCE(p.frozen, false) \
             FROM users u \
             LEFT JOIN user_profiles p ON p.id = u.id \
             WHERE u.wallet_address = $1 \
             LIMIT 1",
        )
        .bind(input)
        .fetch_optional(pool)
        .await
    };

    match result {
        Ok(Some((_, true))) => Err(RecipientError::Blocked),
        Ok(Some((user_id, false))) => Ok(user_id),
        Ok(None) => Err(RecipientError::NotFound),
        Err(err) => Err(RecipientError::Database(err.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limiter() -> RecipientLookupLimiter {
        RecipientLookupLimiter::default()
    }

    /// The identifier format detection is pure and can be exercised without a
    /// live database by mirroring the branch selection used in
    /// [`resolve_recipient`].
    #[derive(Debug, PartialEq, Eq)]
    enum IdentifierKind {
        Tag(String),
        Email(String),
        Wallet(String),
        Empty,
    }

    fn classify(input: &str) -> IdentifierKind {
        let input = input.trim();
        if input.is_empty() {
            return IdentifierKind::Empty;
        }
        if let Some(tag) = input.strip_prefix('@') {
            if tag.is_empty() {
                return IdentifierKind::Empty;
            }
            return IdentifierKind::Tag(tag.to_string());
        }
        if input.contains('@') {
            return IdentifierKind::Email(input.to_string());
        }
        IdentifierKind::Wallet(input.to_string())
    }

    #[test]
    fn classifies_tag_identifier() {
        assert_eq!(classify("@alice"), IdentifierKind::Tag("alice".to_string()));
        assert_eq!(classify("  @bob  "), IdentifierKind::Tag("bob".to_string()));
    }

    #[test]
    fn classifies_email_identifier() {
        assert_eq!(
            classify("alice@example.com"),
            IdentifierKind::Email("alice@example.com".to_string())
        );
    }

    #[test]
    fn classifies_evm_wallet_identifier() {
        let addr = "0x1234567890abcdef1234567890abcdef12345678";
        assert_eq!(classify(addr), IdentifierKind::Wallet(addr.to_string()));
    }

    #[test]
    fn classifies_stellar_wallet_identifier() {
        let addr = "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";
        assert_eq!(classify(addr), IdentifierKind::Wallet(addr.to_string()));
    }

    #[test]
    fn rejects_empty_and_bare_at_identifiers() {
        assert_eq!(classify(""), IdentifierKind::Empty);
        assert_eq!(classify("   "), IdentifierKind::Empty);
        assert_eq!(classify("@"), IdentifierKind::Empty);
    }

    #[test]
    fn error_messages_are_stable() {
        assert_eq!(
            RecipientError::EmptyInput.to_string(),
            "recipient identifier is empty"
        );
        assert_eq!(RecipientError::NotFound.to_string(), "recipient not found");
        assert_eq!(RecipientError::Blocked.to_string(), "recipient not found");
    }

    #[tokio::test]
    async fn lookup_limiter_rejects_a_burst_and_keeps_users_independent() {
        let limiter = limiter();
        let first_user = Uuid::new_v4();
        let second_user = Uuid::new_v4();
        let now = Instant::now();

        for _ in 0..LOOKUP_BUCKET_CAPACITY {
            assert!(limiter.check_at(first_user, now).await.is_ok());
        }
        assert_eq!(
            limiter.check_at(first_user, now).await,
            Err(RecipientError::RateLimited)
        );
        assert!(limiter.check_at(second_user, now).await.is_ok());
    }

    #[tokio::test]
    async fn lookup_limiter_refills_after_the_interval() {
        let limiter = limiter();
        let user_id = Uuid::new_v4();
        let now = Instant::now();

        for _ in 0..LOOKUP_BUCKET_CAPACITY {
            assert!(limiter.check_at(user_id, now).await.is_ok());
        }
        assert_eq!(
            limiter.check_at(user_id, now).await,
            Err(RecipientError::RateLimited)
        );
        assert!(
            limiter
                .check_at(user_id, now + LOOKUP_REFILL_INTERVAL)
                .await
                .is_ok()
        );
    }
}
