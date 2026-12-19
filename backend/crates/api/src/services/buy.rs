//! Pricing rules for buying crypto with Naira.
//!
//! Money is integer-only: Naira is held in kobo (1/100 naira) and the asset in
//! its smallest unit. The rate and fee come from configuration and are never
//! invented here. With either one unset, no quote can be made.

/// How long a quote stays valid. Enforced by the database (`expires_at`), so
/// the quote and the order check agree on the same clock.
pub const QUOTE_LIFETIME_SQL: &str = "2 minutes";

/// The configured terms a quote is priced with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Terms {
    /// Kobo that buy one whole unit of the asset.
    pub kobo_per_unit: i128,
    /// Fee in basis points (1/100 of a percent), taken from the Naira amount.
    pub fee_bps: u32,
}

/// A priced buy, all integers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Priced {
    pub naira_kobo: i128,
    pub fee_kobo: i128,
    pub receive_minor: i128,
}

/// Prices `naira_kobo` for an asset with `asset_decimals` decimals. Returns
/// `None` when the amount is not positive, the terms are unusable, or the
/// arithmetic would overflow.
pub fn price(naira_kobo: i128, terms: Terms, asset_decimals: u32) -> Option<Priced> {
    if naira_kobo <= 0 || terms.kobo_per_unit <= 0 || terms.fee_bps >= 10_000 {
        return None;
    }
    let fee_kobo = naira_kobo.checked_mul(i128::from(terms.fee_bps))? / 10_000;
    let net_kobo = naira_kobo - fee_kobo;
    let scale = 10_i128.checked_pow(asset_decimals)?;
    let receive_minor = net_kobo.checked_mul(scale)? / terms.kobo_per_unit;
    if receive_minor <= 0 {
        return None;
    }
    Some(Priced {
        naira_kobo,
        fee_kobo,
        receive_minor,
    })
}

/// Parses a Naira amount typed by the user ("5000", "5000.5", "5,000.50")
/// into kobo. At most two decimal places, no sign, no empty input.
pub fn parse_naira_to_kobo(input: &str) -> Option<i128> {
    let cleaned: String = input.trim().chars().filter(|c| *c != ',').collect();
    let (whole, frac) = match cleaned.split_once('.') {
        Some((whole, frac)) => (whole, frac),
        None => (cleaned.as_str(), ""),
    };
    if whole.is_empty() || !whole.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    // A dot must be followed by digits: "5." is not an amount.
    if cleaned.contains('.') && frac.is_empty() {
        return None;
    }
    if frac.len() > 2 || !frac.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let whole: i128 = whole.parse().ok()?;
    let frac: i128 = match frac.len() {
        0 => 0,
        1 => frac.parse::<i128>().ok()? * 10,
        _ => frac.parse().ok()?,
    };
    whole.checked_mul(100)?.checked_add(frac)
}

/// Formats an integer amount in its smallest unit as a fixed-point decimal
/// with exactly `decimals` fractional digits ("12.3456789").
pub fn format_fixed(minor: i128, decimals: u32) -> String {
    let scale = 10_i128.pow(decimals);
    let sign = if minor < 0 { "-" } else { "" };
    let abs = minor.abs();
    if decimals == 0 {
        return format!("{sign}{abs}");
    }
    format!(
        "{sign}{}.{:0width$}",
        abs / scale,
        abs % scale,
        width = decimals as usize
    )
}

/// Payment instructions returned by a ramp partner for a buy order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaymentInstructions {
    /// A bank transfer the user must make, with the reference to quote.
    BankTransfer {
        bank_name: String,
        account_number: String,
        account_name: String,
        reference: String,
    },
    /// A hosted checkout page the user must complete.
    CheckoutLink { url: String },
}

/// Result of asking a partner whether an order has been paid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaymentStatus {
    Pending,
    Confirmed,
}

/// Errors a ramp partner can return.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PartnerError {
    /// The partner could not be reached or returned an unusable response.
    Unavailable(String),
    /// The partner rejected the request (bad amount, unknown reference, ...).
    Rejected(String),
}

impl std::fmt::Display for PartnerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PartnerError::Unavailable(msg) => write!(f, "ramp partner unavailable: {msg}"),
            PartnerError::Rejected(msg) => write!(f, "ramp partner rejected request: {msg}"),
        }
    }
}

impl std::error::Error for PartnerError {}

/// The partner interface the buy flow depends on (#404).
///
/// Implementations must be idempotent on `confirm_payment`: asking twice for
/// the same reference must not take payment twice.
#[async_trait::async_trait]
pub trait RampPartner: Send + Sync {
    /// Asks the partner for payment instructions for an order.
    async fn request_payment_instructions(
        &self,
        reference: &str,
        naira_kobo: i128,
    ) -> Result<PaymentInstructions, PartnerError>;

    /// Asks the partner whether the payment for `reference` has settled.
    async fn confirm_payment(&self, reference: &str) -> Result<PaymentStatus, PartnerError>;
}

/// A partner that always reports payment as confirmed. Used by tests and by
/// sandbox runs where no real provider is configured.
#[derive(Debug, Default, Clone)]
pub struct FakeRampPartner;

#[async_trait::async_trait]
impl RampPartner for FakeRampPartner {
    async fn request_payment_instructions(
        &self,
        reference: &str,
        _naira_kobo: i128,
    ) -> Result<PaymentInstructions, PartnerError> {
        Ok(PaymentInstructions::BankTransfer {
            bank_name: "Fake Bank".to_string(),
            account_number: "0000000000".to_string(),
            account_name: "Fake Ramp Partner".to_string(),
            reference: reference.to_string(),
        })
    }

    async fn confirm_payment(&self, _reference: &str) -> Result<PaymentStatus, PartnerError> {
        Ok(PaymentStatus::Confirmed)
    }
}

/// Sandbox HTTP adapter for a ramp provider. Talks to a configurable base URL
/// over JSON; the provider's sandbox is expected to expose:
///
/// - `POST {base_url}/payments` with `{ "reference", "amount_kobo" }` returning
///   `{ "bank_name", "account_number", "account_name" }` or `{ "checkout_url" }`.
/// - `GET {base_url}/payments/{reference}` returning `{ "status": "pending" | "confirmed" }`.
#[derive(Debug, Clone)]
pub struct SandboxRampPartner {
    base_url: String,
    api_key: String,
    client: reqwest::Client,
}

impl SandboxRampPartner {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
            client: reqwest::Client::new(),
        }
    }
}

#[derive(serde::Deserialize)]
struct SandboxInstructionsResponse {
    bank_name: Option<String>,
    account_number: Option<String>,
    account_name: Option<String>,
    checkout_url: Option<String>,
}

#[derive(serde::Deserialize)]
struct SandboxStatusResponse {
    status: String,
}

#[async_trait::async_trait]
impl RampPartner for SandboxRampPartner {
    async fn request_payment_instructions(
        &self,
        reference: &str,
        naira_kobo: i128,
    ) -> Result<PaymentInstructions, PartnerError> {
        let url = format!("{}/payments", self.base_url);
        let body = serde_json::json!({
            "reference": reference,
            "amount_kobo": naira_kobo.to_string(),
        });
        let response = self
            .client
            .post(&url)
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|e| PartnerError::Unavailable(e.to_string()))?;
        if !response.status().is_success() {
            return Err(PartnerError::Rejected(format!(
                "status {}",
                response.status()
            )));
        }
        let parsed: SandboxInstructionsResponse = response
            .json()
            .await
            .map_err(|e| PartnerError::Unavailable(e.to_string()))?;
        if let Some(url) = parsed.checkout_url {
            return Ok(PaymentInstructions::CheckoutLink { url });
        }
        match (
            parsed.bank_name,
            parsed.account_number,
            parsed.account_name,
        ) {
            (Some(bank_name), Some(account_number), Some(account_name)) => {
                Ok(PaymentInstructions::BankTransfer {
                    bank_name,
                    account_number,
                    account_name,
                    reference: reference.to_string(),
                })
            }
            _ => Err(PartnerError::Unavailable(
                "partner returned neither checkout link nor bank details".to_string(),
            )),
        }
    }

    async fn confirm_payment(&self, reference: &str) -> Result<PaymentStatus, PartnerError> {
        let url = format!("{}/payments/{}", self.base_url, reference);
        let response = self
            .client
            .get(&url)
            .bearer_auth(&self.api_key)
            .send()
            .await
            .map_err(|e| PartnerError::Unavailable(e.to_string()))?;
        if !response.status().is_success() {
            return Err(PartnerError::Rejected(format!(
                "status {}",
                response.status()
            )));
        }
        let parsed: SandboxStatusResponse = response
            .json()
            .await
            .map_err(|e| PartnerError::Unavailable(e.to_string()))?;
        match parsed.status.as_str() {
            "confirmed" => Ok(PaymentStatus::Confirmed),
            "pending" => Ok(PaymentStatus::Pending),
            other => Err(PartnerError::Unavailable(format!(
                "unknown partner status {other:?}"
            ))),
        }
    }
}

/// The ledger operation the buy flow needs to credit crypto once an order is
/// paid. Implemented by the API's ledger client; tests use a fake.
#[async_trait::async_trait]
pub trait LedgerCredit: Send + Sync {
    /// Credits `amount_minor` of `asset` to `user_id`, keyed by `reference` so
    /// a retry cannot credit twice.
    async fn credit(
        &self,
        user_id: uuid::Uuid,
        asset: &str,
        amount_minor: i128,
        reference: &str,
    ) -> Result<(), String>;
}

/// Persistence the buy flow needs. Kept as a trait so the service can be
/// tested with an in-memory store.
#[async_trait::async_trait]
pub trait BuyStore: Send + Sync {
    /// Records the payment instructions for an order that is awaiting payment.
    async fn save_payment_instructions(
        &self,
        order_id: uuid::Uuid,
        instructions: &PaymentInstructions,
    ) -> Result<(), String>;

    /// Marks an order completed if it is still awaiting payment. Returns
    /// `true` when this call performed the transition, `false` when the order
    /// was already completed (or not found).
    async fn complete_if_awaiting(&self, order_id: uuid::Uuid) -> Result<bool, String>;
}

/// An order as the buy service sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuyOrder {
    pub id: uuid::Uuid,
    pub user_id: uuid::Uuid,
    pub asset: String,
    pub naira_kobo: i128,
    pub receive_minor: i128,
    pub reference: String,
}

/// The buy service: asks the partner for instructions on creation and credits
/// the ledger exactly once when the partner confirms payment.
pub struct BuyService<P, L, S> {
    partner: P,
    ledger: L,
    store: S,
}

impl<P, L, S> BuyService<P, L, S>
where
    P: RampPartner,
    L: LedgerCredit,
    S: BuyStore,
{
    pub fn new(partner: P, ledger: L, store: S) -> Self {
        Self {
            partner,
            ledger,
            store,
        }
    }

    /// Called when an order is created. Asks the partner for payment
    /// instructions and persists them so the user can pay.
    pub async fn on_order_created(
        &self,
        order: &BuyOrder,
    ) -> Result<PaymentInstructions, PartnerError> {
        let instructions = self
            .partner
            .request_payment_instructions(&order.reference, order.naira_kobo)
            .await?;
        self.store
            .save_payment_instructions(order.id, &instructions)
            .await
            .map_err(PartnerError::Unavailable)?;
        Ok(instructions)
    }

    /// Called when the partner reports payment (webhook or poll). Credits the
    /// ledger once and moves the order from `awaiting_partner` to `completed`.
    /// Safe to call repeatedly: only the first call credits.
    pub async fn on_payment_confirmed(&self, order: &BuyOrder) -> Result<bool, PartnerError> {
        match self.partner.confirm_payment(&order.reference).await? {
            PaymentStatus::Pending => Ok(false),
            PaymentStatus::Confirmed => {
                let transitioned = self
                    .store
                    .complete_if_awaiting(order.id)
                    .await
                    .map_err(PartnerError::Unavailable)?;
                if !transitioned {
                    return Ok(false);
                }
                self.ledger
                    .credit(
                        order.user_id,
                        &order.asset,
                        order.receive_minor,
                        &order.reference,
                    )
                    .await
                    .map_err(PartnerError::Unavailable)?;
                Ok(true)
            }
        }
    }
}
=======

#[cfg(test)]
mod tests {
    use super::*;

    const TERMS: Terms = Terms {
        kobo_per_unit: 150_000,
        fee_bps: 100, // 1%
    };

    #[test]
    fn a_quote_takes_the_fee_then_converts_the_rest() {
        // ₦5,000.00 = 500_000 kobo. Fee 1% = 5_000 kobo. Net 495_000 kobo.
        // 495_000 kobo / 150_000 kobo-per-USDC = 3.3 USDC = 33_000_000 at 7dp.
        let priced = price(500_000, TERMS, 7).unwrap();
        assert_eq!(priced.fee_kobo, 5_000);
        assert_eq!(priced.receive_minor, 33_000_000);
    }

    #[test]
    fn no_fee_means_the_whole_amount_is_converted() {
        let terms = Terms {
            fee_bps: 0,
            ..TERMS
        };
        let priced = price(150_000, terms, 7).unwrap();
        assert_eq!(priced.fee_kobo, 0);
        assert_eq!(priced.receive_minor, 10_000_000);
    }

    #[test]
    fn an_amount_too_small_to_receive_anything_is_refused() {
        // 1 kobo at 10_000_000_000 kobo per USDC is less than one smallest unit.
        let expensive = Terms {
            kobo_per_unit: 10_000_000_000,
            fee_bps: 0,
        };
        assert_eq!(price(1, expensive, 7), None);
    }

    #[test]
    fn non_positive_amounts_and_unusable_terms_are_refused() {
        assert_eq!(price(0, TERMS, 7), None);
        assert_eq!(price(-5, TERMS, 7), None);
        assert_eq!(
            price(
                500_000,
                Terms {
                    kobo_per_unit: 0,
                    fee_bps: 0
                },
                7
            ),
            None
        );
        assert_eq!(
            price(
                500_000,
                Terms {
                    kobo_per_unit: 1,
                    fee_bps: 10_000
                },
                7
            ),
            None
        );
    }

    #[test]
    fn naira_input_is_parsed_into_kobo() {
        assert_eq!(parse_naira_to_kobo("5000"), Some(500_000));
        assert_eq!(parse_naira_to_kobo("5000.5"), Some(500_050));
        assert_eq!(parse_naira_to_kobo("5,000.50"), Some(500_050));
        assert_eq!(parse_naira_to_kobo(" 0.01 "), Some(1));
    }

    #[test]
    fn malformed_naira_input_is_refused() {
        for bad in ["", ".", "-5", "5.", "5.555", "abc", "1e3", "5 000"] {
            assert_eq!(parse_naira_to_kobo(bad), None, "{bad:?} should be refused");
        }
    }

    #[test]
    fn fixed_point_formatting_keeps_every_digit() {
        assert_eq!(format_fixed(33_000_000, 7), "3.3000000");
        assert_eq!(format_fixed(1, 7), "0.0000001");
        assert_eq!(format_fixed(42, 0), "42");
    }
}
