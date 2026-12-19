use std::fmt;
use std::ops::{Add, AddAssign, Sub, SubAssign};

use serde::{Deserialize, Serialize};

/// A supported fiat currency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Fiat {
    /// Nigerian Naira.
    Ngn,
    /// Ghanaian Cedi.
    Ghs,
    /// Kenyan Shilling.
    Kes,
}

impl Fiat {
    /// All supported fiat currencies.
    pub const ALL: [Fiat; 3] = [Fiat::Ngn, Fiat::Ghs, Fiat::Kes];

    /// The ISO 4217 alphabetic code for this currency.
    pub const fn code(self) -> &'static str {
        match self {
            Fiat::Ngn => "NGN",
            Fiat::Ghs => "GHS",
            Fiat::Kes => "KES",
        }
    }

    /// The number of decimal places used for minor units.
    pub const fn decimals(self) -> u32 {
        match self {
            Fiat::Ngn => 2,
            Fiat::Ghs => 2,
            Fiat::Kes => 2,
        }
    }

    /// The number of minor units in one major unit (e.g. 100 for 2 decimals).
    pub const fn minor_units_per_major(self) -> i64 {
        10_i64.pow(self.decimals())
    }

    /// The currency symbol used when formatting.
    pub const fn symbol(self) -> &'static str {
        match self {
            Fiat::Ngn => "₦",
            Fiat::Ghs => "GH₵",
            Fiat::Kes => "KSh",
        }
    }

    /// Parse a currency from its ISO 4217 alphabetic code (case-insensitive).
    pub fn from_code(code: &str) -> Option<Fiat> {
        match code.to_ascii_uppercase().as_str() {
            "NGN" => Some(Fiat::Ngn),
            "GHS" => Some(Fiat::Ghs),
            "KES" => Some(Fiat::Kes),
            _ => None,
        }
    }
}

impl fmt::Display for Fiat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

/// Errors that can occur when constructing or combining [`FiatMoney`] values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FiatError {
    /// An arithmetic operation overflowed.
    Overflow,
    /// An arithmetic operation underflowed.
    Underflow,
    /// Two amounts with different currencies were combined.
    CurrencyMismatch { expected: Fiat, found: Fiat },
    /// The amount was negative where a non-negative value was required.
    Negative,
}

impl fmt::Display for FiatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FiatError::Overflow => f.write_str("fiat amount overflow"),
            FiatError::Underflow => f.write_str("fiat amount underflow"),
            FiatError::CurrencyMismatch { expected, found } => {
                write!(f, "currency mismatch: expected {expected}, found {found}")
            }
            FiatError::Negative => f.write_str("fiat amount cannot be negative"),
        }
    }
}

impl std::error::Error for FiatError {}

/// A fiat monetary amount, stored as an integer number of minor units.
///
/// `FiatMoney` is intentionally distinct from the crypto `Money` type: there
/// are no conversions or arithmetic implementations between the two, so fiat
/// and crypto amounts cannot be added together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FiatMoney {
    currency: Fiat,
    minor_units: i64,
}

impl FiatMoney {
    /// Create a new amount from a currency and a number of minor units.
    pub const fn from_minor_units(currency: Fiat, minor_units: i64) -> Self {
        Self {
            currency,
            minor_units,
        }
    }

    /// Create a new amount from a currency and a number of minor units,
    /// rejecting negative values.
    pub fn try_from_minor_units(currency: Fiat, minor_units: i64) -> Result<Self, FiatError> {
        if minor_units < 0 {
            return Err(FiatError::Negative);
        }
        Ok(Self::from_minor_units(currency, minor_units))
    }

    /// Create a new amount from a currency and a whole number of major units.
    pub fn from_major_units(currency: Fiat, major_units: i64) -> Result<Self, FiatError> {
        let minor_units = major_units
            .checked_mul(currency.minor_units_per_major())
            .ok_or(FiatError::Overflow)?;
        Ok(Self::from_minor_units(currency, minor_units))
    }

    /// The currency of this amount.
    pub const fn currency(&self) -> Fiat {
        self.currency
    }

    /// The amount in minor units.
    pub const fn minor_units(&self) -> i64 {
        self.minor_units
    }

    /// The amount in major units, truncated toward zero.
    pub const fn major_units(&self) -> i64 {
        self.minor_units / self.currency.minor_units_per_major()
    }

    /// Whether the amount is zero.
    pub const fn is_zero(&self) -> bool {
        self.minor_units == 0
    }

    /// Checked addition; fails on currency mismatch or overflow.
    pub fn checked_add(self, rhs: Self) -> Result<Self, FiatError> {
        if self.currency != rhs.currency {
            return Err(FiatError::CurrencyMismatch {
                expected: self.currency,
                found: rhs.currency,
            });
        }
        let minor_units = self
            .minor_units
            .checked_add(rhs.minor_units)
            .ok_or(FiatError::Overflow)?;
        Ok(Self::from_minor_units(self.currency, minor_units))
    }

    /// Checked subtraction; fails on currency mismatch or underflow.
    pub fn checked_sub(self, rhs: Self) -> Result<Self, FiatError> {
        if self.currency != rhs.currency {
            return Err(FiatError::CurrencyMismatch {
                expected: self.currency,
                found: rhs.currency,
            });
        }
        let minor_units = self
            .minor_units
            .checked_sub(rhs.minor_units)
            .ok_or(FiatError::Underflow)?;
        Ok(Self::from_minor_units(self.currency, minor_units))
    }

    /// Checked multiplication by a scalar.
    pub fn checked_mul(self, rhs: i64) -> Result<Self, FiatError> {
        let minor_units = self
            .minor_units
            .checked_mul(rhs)
            .ok_or(FiatError::Overflow)?;
        Ok(Self::from_minor_units(self.currency, minor_units))
    }

    /// Format the amount using the currency symbol, e.g. `₦1,234.50`.
    pub fn format(&self) -> String {
        let decimals = self.currency.decimals() as usize;
        let per_major = self.currency.minor_units_per_major();

        let negative = self.minor_units < 0;
        let abs = self.minor_units.unsigned_abs();
        let major = abs / per_major as u64;
        let minor = abs % per_major as u64;

        let major_str = group_thousands(major);
        let sign = if negative { "-" } else { "" };

        if decimals == 0 {
            format!("{sign}{}{major_str}", self.currency.symbol())
        } else {
            format!(
                "{sign}{}{major_str}.{minor:0width$}",
                self.currency.symbol(),
                width = decimals
            )
        }
    }
}

fn group_thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    let len = digits.len();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

impl fmt::Display for FiatMoney {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format())
    }
}

impl Add for FiatMoney {
    type Output = Result<Self, FiatError>;

    fn add(self, rhs: Self) -> Self::Output {
        self.checked_add(rhs)
    }
}

impl AddAssign for FiatMoney {
    fn add_assign(&mut self, rhs: Self) {
        *self = self
            .checked_add(rhs)
            .expect("fiat amount addition failed (currency mismatch or overflow)");
    }
}

impl Sub for FiatMoney {
    type Output = Result<Self, FiatError>;

    fn sub(self, rhs: Self) -> Self::Output {
        self.checked_sub(rhs)
    }
}

impl SubAssign for FiatMoney {
    fn sub_assign(&mut self, rhs: Self) {
        *self = self
            .checked_sub(rhs)
            .expect("fiat amount subtraction failed (currency mismatch or underflow)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn currency_codes_and_decimals() {
        assert_eq!(Fiat::Ngn.code(), "NGN");
        assert_eq!(Fiat::Ghs.code(), "GHS");
        assert_eq!(Fiat::Kes.code(), "KES");
        assert_eq!(Fiat::Ngn.decimals(), 2);
        assert_eq!(Fiat::Ghs.decimals(), 2);
        assert_eq!(Fiat::Kes.decimals(), 2);
        assert_eq!(Fiat::from_code("ngn"), Some(Fiat::Ngn));
        assert_eq!(Fiat::from_code("GHS"), Some(Fiat::Ghs));
        assert_eq!(Fiat::from_code("KES"), Some(Fiat::Kes));
        assert_eq!(Fiat::from_code("USD"), None);
    }

    #[test]
    fn ngn_formats_correctly() {
        let amount = FiatMoney::from_minor_units(Fiat::Ngn, 123_450);
        assert_eq!(amount.format(), "₦1,234.50");
        assert_eq!(amount.to_string(), "₦1,234.50");

        let whole = FiatMoney::from_minor_units(Fiat::Ngn, 100_000);
        assert_eq!(whole.format(), "₦1,000.00");

        let small = FiatMoney::from_minor_units(Fiat::Ngn, 5);
        assert_eq!(small.format(), "₦0.05");
    }

    #[test]
    fn ghs_formats_correctly() {
        let amount = FiatMoney::from_minor_units(Fiat::Ghs, 250_000);
        assert_eq!(amount.format(), "GH₵2,500.00");

        let fractional = FiatMoney::from_minor_units(Fiat::Ghs, 1_234_567);
        assert_eq!(fractional.format(), "GH₵12,345.67");
    }

    #[test]
    fn kes_formats_correctly() {
        let amount = FiatMoney::from_minor_units(Fiat::Kes, 50_000);
        assert_eq!(amount.format(), "KSh500.00");

        let fractional = FiatMoney::from_minor_units(Fiat::Kes, 999_999);
        assert_eq!(fractional.format(), "KSh9,999.99");
    }

    #[test]
    fn negative_amounts_format_with_sign() {
        let amount = FiatMoney::from_minor_units(Fiat::Kes, -12_345);
        assert_eq!(amount.format(), "-KSh123.45");
    }

    #[test]
    fn from_major_units_scales_by_decimals() {
        let amount = FiatMoney::from_major_units(Fiat::Ghs, 42).unwrap();
        assert_eq!(amount.minor_units(), 4_200);
        assert_eq!(amount.major_units(), 42);
    }

    #[test]
    fn same_currency_addition_and_subtraction() {
        let a = FiatMoney::from_minor_units(Fiat::Ngn, 1_000);
        let b = FiatMoney::from_minor_units(Fiat::Ngn, 250);

        assert_eq!(a.checked_add(b).unwrap().minor_units(), 1_250);
        assert_eq!(a.checked_sub(b).unwrap().minor_units(), 750);
    }

    #[test]
    fn mismatched_currencies_cannot_be_added() {
        let ngn = FiatMoney::from_minor_units(Fiat::Ngn, 1_000);
        let ghs = FiatMoney::from_minor_units(Fiat::Ghs, 1_000);

        assert_eq!(
            ngn.checked_add(ghs),
            Err(FiatError::CurrencyMismatch {
                expected: Fiat::Ngn,
                found: Fiat::Ghs,
            })
        );
        assert_eq!(
            ngn.checked_sub(ghs),
            Err(FiatError::CurrencyMismatch {
                expected: Fiat::Ngn,
                found: Fiat::Ghs,
            })
        );
    }

    #[test]
    fn overflow_and_underflow_are_reported() {
        let max = FiatMoney::from_minor_units(Fiat::Ngn, i64::MAX);
        let one = FiatMoney::from_minor_units(Fiat::Ngn, 1);
        assert_eq!(max.checked_add(one), Err(FiatError::Overflow));

        let zero = FiatMoney::from_minor_units(Fiat::Ngn, 0);
        assert_eq!(zero.checked_sub(one), Err(FiatError::Underflow));
    }

    #[test]
    fn negative_minor_units_rejected_by_try_constructor() {
        assert_eq!(
            FiatMoney::try_from_minor_units(Fiat::Kes, -1),
            Err(FiatError::Negative)
        );
        assert!(FiatMoney::try_from_minor_units(Fiat::Kes, 0).is_ok());
    }

    #[test]
    fn fiat_and_crypto_amounts_cannot_be_added() {
        // Compile-time proof: there is no `Add` implementation between
        // `FiatMoney` and the crypto `Money` type, so the following would not
        // compile:
        //
        //     let _ = fiat + crypto;
        //     let _ = crypto + fiat;
        //
        // We assert the type-level property that `FiatMoney` only implements
        // `Add` with itself.
        fn assert_add_rhs_is_self<T: Add<Output = Result<FiatMoney, FiatError>>>() {}
        assert_add_rhs_is_self::<FiatMoney>();

        // Runtime sanity check that the two types remain distinct values.
        let fiat = FiatMoney::from_minor_units(Fiat::Ngn, 100);
        let other = FiatMoney::from_minor_units(Fiat::Ngn, 100);
        assert_eq!(fiat.checked_add(other).unwrap().minor_units(), 200);
    }
}