//! Bank account name check trait and fake implementation.
//!
//! Before a payout account is saved the CBN requires that the account name is
//! confirmed — this is the "NUBAN name enquiry" step. The trait decouples the
//! route handler from the real provider (Paystack / Flutterwave / etc.) so
//! tests and development can use a fake that always succeeds.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NameCheckError {
    #[error("the bank code and account number combination was not found")]
    NotFound,
    #[error("name check provider is unavailable")]
    Unavailable,
    #[error("provider error: {0}")]
    Provider(String),
}

/// Result of a successful name enquiry.
#[derive(Debug, Clone)]
pub struct AccountName {
    /// The name the bank has on record for this account, title-cased.
    pub name: String,
}

/// Performs a NUBAN name enquiry with a payment partner.
///
/// Implementations must not log the full account number.
pub trait BankNameCheck: Send + Sync {
    fn lookup(&self, bank_code: &str, account_number: &str) -> Result<AccountName, NameCheckError>;
}

// ── Fake implementation ───────────────────────────────────────────────────────

/// Always returns "Verified Account Holder" regardless of the inputs.
/// Used in development and tests.
pub struct FakeBankNameCheck;

impl BankNameCheck for FakeBankNameCheck {
    fn lookup(
        &self,
        _bank_code: &str,
        _account_number: &str,
    ) -> Result<AccountName, NameCheckError> {
        Ok(AccountName {
            name: "Verified Account Holder".to_owned(),
        })
    }
}

/// Always returns `NameCheckError::NotFound`. Useful for testing failure paths.
pub struct FakeBankNameCheckFails;

impl BankNameCheck for FakeBankNameCheckFails {
    fn lookup(
        &self,
        _bank_code: &str,
        _account_number: &str,
    ) -> Result<AccountName, NameCheckError> {
        Err(NameCheckError::NotFound)
    }
}

/// Normalizes a name into lowercase alphanumeric tokens for fuzzy matching.
fn normalize_name_tokens(name: &str) -> Vec<String> {
    name.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(|t| t.to_ascii_lowercase())
        .collect()
}

/// Documented fuzzy-match rule:
/// Two names match when at least 2 tokens overlap (or all tokens of a 1-token
/// name match), ignoring case, punctuation, and middle-name ordering.
pub fn names_match(verified_kyc_name: &str, bank_account_name: &str) -> bool {
    let kyc_tokens: HashSet<String> = normalize_name_tokens(verified_kyc_name).into_iter().collect();
    let bank_tokens: HashSet<String> = normalize_name_tokens(bank_account_name).into_iter().collect();
    if kyc_tokens.is_empty() || bank_tokens.is_empty() {
        return false;
    }
    let overlap = kyc_tokens.intersection(&bank_tokens).count();
    let min_required = kyc_tokens.len().min(bank_tokens.len()).min(2);
    overlap >= min_required
}

/// Paystack NUBAN name-enquiry client with short-lived in-memory caching.
pub struct PaystackBankNameCheck {
    secret_key: String,
    base_url: String,
    cache_ttl: Duration,
    cache: Mutex<HashMap<(String, String), (AccountName, Instant)>>,
}

impl PaystackBankNameCheck {
    pub fn new(secret_key: impl Into<String>) -> Self {
        Self::with_base_url(secret_key, "https://api.paystack.co", Duration::from_secs(300))
    }

    pub fn with_base_url(
        secret_key: impl Into<String>,
        base_url: impl Into<String>,
        cache_ttl: Duration,
    ) -> Self {
        Self {
            secret_key: secret_key.into(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            cache_ttl,
            cache: Mutex::new(HashMap::new()),
        }
    }

    fn get_cached(&self, bank_code: &str, account_number: &str) -> Option<AccountName> {
        let guard = self.cache.lock().ok()?;
        let key = (bank_code.to_owned(), account_number.to_owned());
        guard.get(&key).and_then(|(name, expires_at)| {
            if Instant::now() < *expires_at {
                Some(name.clone())
            } else {
                None
            }
        })
    }

    fn set_cached(&self, bank_code: &str, account_number: &str, name: AccountName) {
        if let Ok(mut guard) = self.cache.lock() {
            guard.insert(
                (bank_code.to_owned(), account_number.to_owned()),
                (name, Instant::now() + self.cache_ttl),
            );
        }
    }
}

impl BankNameCheck for PaystackBankNameCheck {
    fn lookup(&self, bank_code: &str, account_number: &str) -> Result<AccountName, NameCheckError> {
        if self.secret_key.trim().is_empty() {
            return Err(NameCheckError::Unavailable);
        }
        if let Some(cached) = self.get_cached(bank_code, account_number) {
            return Ok(cached);
        }

        let url = format!(
            "{}/bank/resolve?account_number={}&bank_code={}",
            self.base_url, account_number, bank_code
        );
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| NameCheckError::Unavailable)?;

        let resp = client
            .get(&url)
            .bearer_auth(&self.secret_key)
            .send()
            .map_err(|_| NameCheckError::Unavailable)?;

        let status = resp.status();
        if status.as_u16() == 404 || status.as_u16() == 422 {
            return Err(NameCheckError::NotFound);
        }
        if status.is_server_error() || status.as_u16() == 429 {
            return Err(NameCheckError::Unavailable);
        }

        let body: serde_json::Value = resp.json().map_err(|_| NameCheckError::Unavailable)?;
        if !body.get("status").and_then(|v| v.as_bool()).unwrap_or(false) {
            return Err(NameCheckError::NotFound);
        }
        let account_name = body
            .get("data")
            .and_then(|d| d.get("account_name"))
            .and_then(|n| n.as_str())
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .ok_or(NameCheckError::NotFound)?;

        let result = AccountName {
            name: account_name.to_owned(),
        };
        self.set_cached(bank_code, account_number, result.clone());
        Ok(result)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn fake_check_returns_a_name() {
        let checker = FakeBankNameCheck;
        let result = checker.lookup("044", "0123456789").unwrap();
        assert!(!result.name.is_empty());
    }

    #[test]
    fn fake_failing_check_returns_not_found() {
        let checker = FakeBankNameCheckFails;
        let err = checker.lookup("044", "0123456789").unwrap_err();
        assert_eq!(err, NameCheckError::NotFound);
    }

    #[test]
    fn fuzzy_name_match_accepts_reordered_names_and_rejects_mismatches() {
        assert!(names_match("Adaeze Obi", "OBI ADAEZE CHINWE"));
        assert!(!names_match("Adaeze Obi", "Chinedu Okafor"));
        assert!(!names_match("", "Adaeze Obi"));
    }

    #[test]
    fn paystack_returns_unavailable_without_secret_key() {
        let checker = PaystackBankNameCheck::new("");
        assert_eq!(checker.lookup("044", "0123456789").unwrap_err(), NameCheckError::Unavailable);
    }
}
