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

/// Performs a NUBAN name enquiry with a payment partner.
///
/// Implementations must not log the full account number.
pub trait BankNameCheck: Send + Sync {
    fn lookup(&self, bank_code: &str, account_number: &str) -> Result<AccountName, NameCheckError>;

    /// Destination-agnostic name enquiry entry point.
    ///
    /// `country` is an ISO 3166-1 alpha-2 code (e.g. `"NG"`, `"KE"`) and
    /// `destination_type` identifies the kind of payout destination (e.g.
    /// `"bank"`, `"mpesa"`). `identifier` is the bank code for bank accounts,
    /// or the normalised E.164 phone number for mobile money destinations.
    ///
    /// The default implementation delegates bank accounts to [`Self::lookup`]
    /// and rejects other destination types as unsupported. Implementations
    /// must not log full account or phone numbers.
    fn lookup_destination(
        &self,
        country: &str,
        destination_type: &str,
        identifier: &str,
    ) -> Result<AccountName, NameCheckError> {
        match destination_type {
            "bank" => self.lookup(country, identifier),
            other => Err(NameCheckError::Provider(format!(
                "unsupported destination type: {other}"
            ))),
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

    fn lookup_destination(
        &self,
        _country: &str,
        destination_type: &str,
        _identifier: &str,
    ) -> Result<AccountName, NameCheckError> {
        match destination_type {
            "bank" | "mpesa" => Ok(AccountName {
                name: "Verified Account Holder".to_owned(),
            }),
            other => Err(NameCheckError::Provider(format!(
                "unsupported destination type: {other}"
            ))),
        }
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
    fn fake_check_succeeds_for_mpesa_numbers() {
        let checker = FakeBankNameCheck;
        let result = checker
            .lookup_destination("KE", "mpesa", "+254712345678")
            .unwrap();
        assert!(!result.name.is_empty());
    }

    #[test]
    fn fake_check_succeeds_for_bank_destinations() {
        let checker = FakeBankNameCheck;
        let result = checker
            .lookup_destination("NG", "bank", "0123456789")
            .unwrap();
        assert!(!result.name.is_empty());
    }

    #[test]
    fn fake_check_rejects_unknown_destination_type() {
        let checker = FakeBankNameCheck;
        let err = checker
            .lookup_destination("KE", "card", "+254712345678")
            .unwrap_err();
        assert!(matches!(err, NameCheckError::Provider(_)));
    }

    #[test]
    fn default_lookup_destination_delegates_bank_accounts() {
        struct BankOnly;
        impl BankNameCheck for BankOnly {
            fn lookup(
                &self,
                bank_code: &str,
                account_number: &str,
            ) -> Result<AccountName, NameCheckError> {
                Ok(AccountName {
                    name: format!("{bank_code}:{account_number}"),
                })
            }
        }

        let checker = BankOnly;
        let result = checker
            .lookup_destination("NG", "bank", "0123456789")
            .unwrap();
        assert_eq!(result.name, "NG:0123456789");

        let err = checker
            .lookup_destination("KE", "mpesa", "+254712345678")
            .unwrap_err();
        assert!(matches!(err, NameCheckError::Provider(_)));
    }
}
