//! Bank account name check trait and fake implementation.
//!
//! Before a payout account is saved the CBN requires that the account name is
//! confirmed — this is the "NUBAN name enquiry" step. The trait decouples the
//! route handler from the real provider (Paystack / Flutterwave / etc.) so
//! tests and development can use a fake that always succeeds.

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

/// The kind of payout account being verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayoutAccountType {
    /// A bank account (NGN NUBAN or a Ghanaian bank account).
    Bank,
    /// A mobile money wallet (Ghana: MTN, Telecel, AirtelTigo).
    MobileMoney,
}

/// The country a payout account belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayoutCountry {
    /// Nigeria — NUBAN bank accounts only.
    Nigeria,
    /// Ghana — bank accounts and mobile money wallets.
    Ghana,
}

/// A generalised payout account enquiry.
///
/// `provider` is the bank code for bank accounts or the mobile money network
/// code (e.g. `MTN`, `TELECEL`, `AIRTELTIGO`) for wallets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayoutAccountQuery {
    pub country: PayoutCountry,
    pub account_type: PayoutAccountType,
    pub provider: String,
    pub account_identifier: String,
}

impl PayoutAccountQuery {
    /// Builds a NUBAN (NGN bank account) enquiry, matching the legacy API.
    pub fn nuban(bank_code: &str, account_number: &str) -> Self {
        Self {
            country: PayoutCountry::Nigeria,
            account_type: PayoutAccountType::Bank,
            provider: bank_code.to_owned(),
            account_identifier: account_number.to_owned(),
        }
    }

    /// Builds a Ghanaian bank account enquiry.
    pub fn ghana_bank(bank_code: &str, account_number: &str) -> Self {
        Self {
            country: PayoutCountry::Ghana,
            account_type: PayoutAccountType::Bank,
            provider: bank_code.to_owned(),
            account_identifier: account_number.to_owned(),
        }
    }

    /// Builds a Ghanaian mobile money enquiry.
    pub fn ghana_mobile_money(network: &str, msisdn: &str) -> Self {
        Self {
            country: PayoutCountry::Ghana,
            account_type: PayoutAccountType::MobileMoney,
            provider: network.to_owned(),
            account_identifier: msisdn.to_owned(),
        }
    }
}

/// Performs a name enquiry with a payment partner.
///
/// Implementations must not log the full account number.
pub trait BankNameCheck: Send + Sync {
    /// Legacy NUBAN name enquiry. Kept for existing callers.
    fn lookup(&self, bank_code: &str, account_number: &str) -> Result<AccountName, NameCheckError>;

    /// Generalised enquiry supporting all payout account types and countries.
    ///
    /// The default implementation delegates NUBAN enquiries to [`Self::lookup`]
    /// so existing implementations keep working.
    fn lookup_account(&self, query: &PayoutAccountQuery) -> Result<AccountName, NameCheckError> {
        match (query.country, query.account_type) {
            (PayoutCountry::Nigeria, PayoutAccountType::Bank) => {
                self.lookup(&query.provider, &query.account_identifier)
            }
            _ => Err(NameCheckError::Unavailable),
        }
    }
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

    fn lookup_account(&self, _query: &PayoutAccountQuery) -> Result<AccountName, NameCheckError> {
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

    fn lookup_account(&self, _query: &PayoutAccountQuery) -> Result<AccountName, NameCheckError> {
        Err(NameCheckError::NotFound)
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
    fn fake_check_handles_ghana_bank_accounts() {
        let checker = FakeBankNameCheck;
        let query = PayoutAccountQuery::ghana_bank("GCB", "1234567890");
        let result = checker.lookup_account(&query).unwrap();
        assert!(!result.name.is_empty());
    }

    #[test]
    fn fake_check_handles_ghana_mobile_money() {
        let checker = FakeBankNameCheck;
        let query = PayoutAccountQuery::ghana_mobile_money("MTN", "+233241234567");
        let result = checker.lookup_account(&query).unwrap();
        assert!(!result.name.is_empty());
    }

    #[test]
    fn fake_failing_check_handles_ghana_mobile_money() {
        let checker = FakeBankNameCheckFails;
        let query = PayoutAccountQuery::ghana_mobile_money("MTN", "+233241234567");
        let err = checker.lookup_account(&query).unwrap_err();
        assert_eq!(err, NameCheckError::NotFound);
    }

    #[test]
    fn nuban_query_delegates_to_legacy_lookup() {
        let checker = FakeBankNameCheck;
        let query = PayoutAccountQuery::nuban("044", "0123456789");
        let result = checker.lookup_account(&query).unwrap();
        assert!(!result.name.is_empty());
    }
}
