//! Payout accounts: the bank accounts and mobile money wallets that receive
//! fiat from sales.
//!
//! An account is saved only after the payout partner confirms the account name
//! (the NUBAN name enquiry for Nigeria, the account name enquiry for Ghana).
//! The name check is performed by the configured [`BankNameCheck`] provider —
//! in development and tests a fake always succeeds.
//!
//! Accounts are generalised to (country, type, provider, account identifier,
//! holder name). Nigeria supports NUBAN bank accounts; Ghana supports bank
//! accounts and mobile money wallets (MTN, Telecel, AirtelTigo).
//!
//! The full account number is never returned in list responses: only the last
//! four digits are included, as `account_number_last4`.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;

use crate::AppState;
use crate::error::ApiError;
use crate::routes::auth::AuthUser;
use crate::services::bank_name_check::NameCheckError;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/bank-accounts", get(list_accounts).post(add_account))
        .route("/bank-accounts/{id}", delete(remove_account))
}

// ── Validation ────────────────────────────────────────────────────────────────

/// The country a payout account belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Country {
    Ng,
    Gh,
}

impl Country {
    pub fn as_str(self) -> &'static str {
        match self {
            Country::Ng => "NG",
            Country::Gh => "GH",
        }
    }

    /// The fiat currency payouts to this country are made in.
    pub fn currency(self) -> &'static str {
        match self {
            Country::Ng => "NGN",
            Country::Gh => "GHS",
        }
    }

    pub fn parse(value: &str) -> Result<Self, ApiError> {
        match value.to_ascii_uppercase().as_str() {
            "NG" => Ok(Country::Ng),
            "GH" => Ok(Country::Gh),
            _ => Err(ApiError::BadRequest(
                "Country must be NG or GH.".to_string(),
            )),
        }
    }
}

/// The kind of payout account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountType {
    Bank,
    MobileMoney,
}

impl AccountType {
    pub fn as_str(self) -> &'static str {
        match self {
            AccountType::Bank => "bank",
            AccountType::MobileMoney => "mobile_money",
        }
    }

    pub fn parse(value: &str) -> Result<Self, ApiError> {
        match value.to_ascii_lowercase().as_str() {
            "bank" => Ok(AccountType::Bank),
            "mobile_money" => Ok(AccountType::MobileMoney),
            _ => Err(ApiError::BadRequest(
                "Account type must be bank or mobile_money.".to_string(),
            )),
        }
    }
}

/// A Ghanaian mobile money provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MobileMoneyProvider {
    Mtn,
    Telecel,
    AirtelTigo,
}

impl MobileMoneyProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            MobileMoneyProvider::Mtn => "mtn",
            MobileMoneyProvider::Telecel => "telecel",
            MobileMoneyProvider::AirtelTigo => "airteltigo",
        }
    }

    pub fn parse(value: &str) -> Result<Self, ApiError> {
        match value.to_ascii_lowercase().as_str() {
            "mtn" => Ok(MobileMoneyProvider::Mtn),
            "telecel" => Ok(MobileMoneyProvider::Telecel),
            "airteltigo" => Ok(MobileMoneyProvider::AirtelTigo),
            _ => Err(ApiError::BadRequest(
                "Mobile money provider must be mtn, telecel or airteltigo.".to_string(),
            )),
        }
    }

    /// The national significant number prefixes (after the +233 country code)
    /// that belong to this provider.
    pub fn prefixes(self) -> &'static [&'static str] {
        match self {
            MobileMoneyProvider::Mtn => &["24", "54", "55", "59"],
            MobileMoneyProvider::Telecel => &["20", "50"],
            MobileMoneyProvider::AirtelTigo => &["26", "27", "56", "57"],
        }
    }
}

/// A CBN bank code: 3 to 6 digits.
pub fn validate_bank_code(code: &str) -> Result<(), ApiError> {
    let ok = (3..=6).contains(&code.len()) && code.chars().all(|c| c.is_ascii_digit());
    if ok {
        Ok(())
    } else {
        Err(ApiError::BadRequest(
            "Bank code must be 3 to 6 digits.".to_string(),
        ))
    }
}

/// A Ghanaian bank account number: 8 to 16 digits.
pub fn validate_ghana_bank_account_number(number: &str) -> Result<(), ApiError> {
    let ok = (8..=16).contains(&number.len()) && number.chars().all(|c| c.is_ascii_digit());
    if ok {
        Ok(())
    } else {
        Err(ApiError::BadRequest(
            "Ghana bank account number must be 8 to 16 digits.".to_string(),
        ))
    }
}

/// Normalises a Ghanaian mobile money number to `+233XXXXXXXXX` form.
///
/// Accepts `+233XXXXXXXXX`, `233XXXXXXXXX`, `0XXXXXXXXX` and the bare
/// 9-digit national number. Returns the normalised number and the provider
/// implied by its prefix.
pub fn normalise_ghana_mobile_money(number: &str) -> Result<(String, MobileMoneyProvider), ApiError> {
    let trimmed = number.trim();
    let national = if let Some(rest) = trimmed.strip_prefix("+233") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("233") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix('0') {
        rest
    } else {
        trimmed
    };

    if national.len() != 9 || !national.chars().all(|c| c.is_ascii_digit()) {
        return Err(ApiError::BadRequest(
            "Mobile money number must be a Ghanaian number in +233 format.".to_string(),
        ));
    }

    let prefix = &national[..2];
    let provider = [
        MobileMoneyProvider::Mtn,
        MobileMoneyProvider::Telecel,
        MobileMoneyProvider::AirtelTigo,
    ]
    .into_iter()
    .find(|p| p.prefixes().contains(&prefix))
    .ok_or_else(|| {
        ApiError::BadRequest(
            "Mobile money number prefix is not a recognised Ghanaian network prefix.".to_string(),
        )
    })?;

    Ok((format!("+233{national}"), provider))
}

/// A NUBAN account number: exactly 10 digits.
pub fn validate_account_number(number: &str) -> Result<(), ApiError> {
    if number.len() == 10 && number.chars().all(|c| c.is_ascii_digit()) {
        Ok(())
    } else {
        Err(ApiError::BadRequest(
            "Account number must be exactly 10 digits.".to_string(),
        ))
    }
}

/// Computes the CBN NUBAN check digit for a 3-digit bank code and the first
/// nine digits of the account number. Returns `None` on malformed input.
pub fn nuban_check_digit(bank_code: &str, serial: &str) -> Option<u32> {
    const WEIGHTS: [u32; 12] = [3, 7, 3, 3, 7, 3, 3, 7, 3, 3, 7, 3];
    if bank_code.len() != 3 || serial.len() != 9 {
        return None;
    }
    let mut sum = 0u32;
    for (digit, weight) in bank_code.chars().chain(serial.chars()).zip(WEIGHTS) {
        sum += digit.to_digit(10)? * weight;
    }
    Some((10 - sum % 10) % 10)
}

/// Rejects a 10-digit account number whose NUBAN check digit does not match,
/// so a typo is caught before a paid name enquiry. Only banks with a 3-digit
/// CBN code use NUBAN; other (e.g. fintech) codes are not checked here.
pub fn validate_nuban_check_digit(bank_code: &str, number: &str) -> Result<(), ApiError> {
    if bank_code.len() != 3 || number.len() != 10 {
        return Ok(());
    }
    let (serial, check) = number.split_at(9);
    match nuban_check_digit(bank_code, serial) {
        Some(expected) if check.chars().next().and_then(|c| c.to_digit(10)) == Some(expected) => {
            Ok(())
        }
        _ => Err(ApiError::BadRequest(
            "Account number is not valid for this bank. Check for a typo.".to_string(),
        )),
    }
}

// ── Request / response types ──────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct AddAccountRequest {
    /// Country of the payout account: `NG` (default) or `GH`.
    #[serde(default = "default_country")]
    pub country: String,
    /// `bank` (default) or `mobile_money`.
    #[serde(default = "default_account_type")]
    pub account_type: String,
    /// Bank code (Nigeria) or mobile money provider (Ghana).
    #[serde(default)]
    pub provider: Option<String>,
    /// Bank code, kept for backwards compatibility with Nigerian clients.
    #[serde(default)]
    pub bank_code: Option<String>,
    /// Account number or mobile money number.
    pub account_number: String,
    /// Name of the account holder.
    #[serde(default)]
    pub holder_name: Option<String>,
}

fn default_country() -> String {
    "NG".to_string()
}

fn default_account_type() -> String {
    "bank".to_string()
}

/// An account as the owner sees it. The number is masked to its last four digits.
#[derive(Debug, Serialize)]
pub struct BankAccountResponse {
    pub id: Uuid,
    pub country: String,
    pub account_type: String,
    pub provider: String,
    pub currency: String,
    pub bank_code: String,
    /// Last 4 digits only — the full number is never returned.
    pub account_number_last4: String,
    /// The name the payout partner confirmed for this account.
    pub account_name: String,
    pub verified: bool,
}

// ── Handlers ──────────────────────────────────────────────────────────────────

async fn list_accounts(
    auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<BankAccountResponse>>, ApiError> {
    let user_id = auth.user_id(state.config.jwt_secret.as_bytes())?.as_uuid();
    let db = state
        .database
        .as_ref()
        .ok_or(ApiError::DatabaseUnavailable)?;

    let rows = sqlx::query(
        "SELECT id, country, account_type, provider, currency, bank_code, \
                account_number, account_name, verified \
         FROM bank_accounts \
         WHERE user_id = $1 ORDER BY created_at",
    )
    .bind(user_id)
    .fetch_all(db)
    .await
    .map_err(db_error)?;

    let accounts = rows
        .iter()
        .map(|row| -> Result<BankAccountResponse, ApiError> {
            let number: String = row.try_get("account_number").map_err(db_error)?;
            Ok(BankAccountResponse {
                id: row.try_get("id").map_err(db_error)?,
                country: row.try_get("country").map_err(db_error)?,
                account_type: row.try_get("account_type").map_err(db_error)?,
                provider: row.try_get("provider").map_err(db_error)?,
                currency: row.try_get("currency").map_err(db_error)?,
                bank_code: row.try_get("bank_code").map_err(db_error)?,
                account_number_last4: number[number.len() - 4..].to_string(),
                account_name: row.try_get("account_name").map_err(db_error)?,
                verified: row.try_get("verified").map_err(db_error)?,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(accounts))
}

async fn add_account(
    auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<AddAccountRequest>,
) -> Result<(StatusCode, Json<BankAccountResponse>), ApiError> {
    let user_id = auth.user_id(state.config.jwt_secret.as_bytes())?.as_uuid();
    let db = state
        .database
        .as_ref()
        .ok_or(ApiError::DatabaseUnavailable)?;

    let country = Country::parse(&req.country)?;
    let account_type = AccountType::parse(&req.account_type)?;

    // Resolve the provider and validate the account identifier for the
    // (country, type) pair.
    let (provider, account_number) = match (country, account_type) {
        (Country::Ng, AccountType::Bank) => {
            let bank_code = req
                .provider
                .clone()
                .or_else(|| req.bank_code.clone())
                .ok_or_else(|| ApiError::BadRequest("Bank code is required.".to_string()))?;
            validate_bank_code(&bank_code)?;
            validate_account_number(&req.account_number)?;
            validate_nuban_check_digit(&bank_code, &req.account_number)?;
            (bank_code, req.account_number.clone())
        }
        (Country::Ng, AccountType::MobileMoney) => {
            return Err(ApiError::BadRequest(
                "Mobile money accounts are not supported in Nigeria.".to_string(),
            ));
        }
        (Country::Gh, AccountType::Bank) => {
            let bank_code = req
                .provider
                .clone()
                .or_else(|| req.bank_code.clone())
                .ok_or_else(|| ApiError::BadRequest("Bank code is required.".to_string()))?;
            validate_bank_code(&bank_code)?;
            validate_ghana_bank_account_number(&req.account_number)?;
            (bank_code, req.account_number.clone())
        }
        (Country::Gh, AccountType::MobileMoney) => {
            let (normalised, detected) = normalise_ghana_mobile_money(&req.account_number)?;
            if let Some(requested) = req.provider.as_deref() {
                let requested = MobileMoneyProvider::parse(requested)?;
                if requested != detected {
                    return Err(ApiError::BadRequest(
                        "Mobile money number does not belong to the selected provider."
                            .to_string(),
                    ));
                }
            }
            (detected.as_str().to_string(), normalised)
        }
    };

    // Cap accounts per user before the paid name check (#697).
    crate::routes::bank_account_cap::enforce_cap(db, user_id, &provider, &account_number).await?;

    // Name enquiry with the configured provider. Logs only the last 4 digits.
    let account_name = state
        .bank_name_check
        .lookup(&provider, &account_number)
        .map_err(|e| match e {
            NameCheckError::NotFound => ApiError::BadRequest(
                "Account not found: check the bank code and account number.".to_string(),
            ),
            NameCheckError::Unavailable => {
                ApiError::Unavailable("Bank name check is temporarily unavailable.".to_string())
            }
            NameCheckError::Provider(msg) => {
                ApiError::Internal(anyhow::anyhow!("name check provider error: {msg}"))
            }
        })?
        .name;

    let holder_name = req
        .holder_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(&account_name)
        .to_string();

    let row = sqlx::query(
        "INSERT INTO bank_accounts \
             (id, user_id, country, account_type, provider, currency, bank_code, \
              account_number, account_name, holder_name, verified) \
         VALUES (gen_random_uuid(), $1, $2, $3, $4, $5, $6, $7, $8, $9, true) \
         ON CONFLICT (user_id, bank_code, account_number) \
         DO UPDATE SET account_name = EXCLUDED.account_name, \
                       holder_name = EXCLUDED.holder_name, verified = true \
         RETURNING id",
    )
    .bind(user_id)
    .bind(country.as_str())
    .bind(account_type.as_str())
    .bind(&provider)
    .bind(country.currency())
    .bind(&provider)
    .bind(&account_number)
    .bind(&account_name)
    .bind(&holder_name)
    .fetch_one(db)
    .await
    .map_err(db_error)?;

    let id: Uuid = row.try_get("id").map_err(db_error)?;
    let last4 = account_number[account_number.len() - 4..].to_string();

    Ok((
        StatusCode::CREATED,
        Json(BankAccountResponse {
            id,
            country: country.as_str().to_string(),
            account_type: account_type.as_str().to_string(),
            provider,
            currency: country.currency().to_string(),
            bank_code: provider,
            account_number_last4: last4,
            account_name,
            verified: true,
        }),
    ))
}

async fn remove_account(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let user_id = auth.user_id(state.config.jwt_secret.as_bytes())?.as_uuid();
    let db = state
        .database
        .as_ref()
        .ok_or(ApiError::DatabaseUnavailable)?;

    // Only the owner's account can be removed: another user's id is simply not found.
    let removed =
        sqlx::query("DELETE FROM bank_accounts WHERE id = $1 AND user_id = $2 RETURNING id")
            .bind(id)
            .bind(user_id)
            .fetch_optional(db)
            .await
            .map_err(db_error)?;

    match removed {
        Some(_) => Ok(StatusCode::NO_CONTENT),
        None => Err(ApiError::NotFound),
    }
}

fn db_error(error: sqlx::Error) -> ApiError {
    ApiError::Internal(anyhow::anyhow!("bank account database error: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_numbers_must_be_ten_digits() {
        assert!(validate_account_number("0123456789").is_ok());
        for bad in ["", "012345678", "01234567890", "012345678a", " 123456789"] {
            assert!(
                validate_account_number(bad).is_err(),
                "{bad:?} should be refused"
            );
        }
    }

    #[test]
    fn bank_codes_are_three_to_six_digits() {
        assert!(validate_bank_code("044").is_ok());
        assert!(validate_bank_code("100004").is_ok());
        for bad in ["", "04", "1234567", "04a", "0 44"] {
            assert!(
                validate_bank_code(bad).is_err(),
                "{bad:?} should be refused"
            );
        }
    }

    #[test]
    fn nuban_check_digit_matches_known_numbers() {
        // 044 + 012345678: weighted sum 196 -> check digit 4.
        assert_eq!(nuban_check_digit("044", "012345678"), Some(4));
        // 058 + 000000000: sum 5*7+8*3 = 59 -> check digit 1.
        assert_eq!(nuban_check_digit("058", "000000000"), Some(1));
        // A sum that is a multiple of ten yields check digit 0.
        assert_eq!(nuban_check_digit("000", "000000000"), Some(0));
        assert!(validate_nuban_check_digit("044", "0123456784").is_ok());
        assert!(validate_nuban_check_digit("058", "0000000001").is_ok());
    }

    #[test]
    fn one_digit_typo_is_rejected() {
        assert!(validate_nuban_check_digit("044", "0123456785").is_err());
        assert!(validate_nuban_check_digit("044", "0123456884").is_err());
    }

    #[test]
    fn non_nuban_bank_codes_are_not_checked() {
        assert!(validate_nuban_check_digit("100004", "0123456780").is_ok());
    }

    #[test]
    fn ghana_bank_account_numbers_are_eight_to_sixteen_digits() {
        assert!(validate_ghana_bank_account_number("12345678").is_ok());
        assert!(validate_ghana_bank_account_number("1234567890123456").is_ok());
        for bad in ["", "1234567", "12345678901234567", "1234567a", " 12345678"] {
            assert!(
                validate_ghana_bank_account_number(bad).is_err(),
                "{bad:?} should be refused"
            );
        }
    }

    #[test]
    fn ghana_mobile_money_numbers_are_normalised_with_provider() {
        let (number, provider) = normalise_ghana_mobile_money("+233241234567").unwrap();
        assert_eq!(number, "+233241234567");
        assert_eq!(provider, MobileMoneyProvider::Mtn);

        let (number, provider) = normalise_ghana_mobile_money("0501234567").unwrap();
        assert_eq!(number, "+233501234567");
        assert_eq!(provider, MobileMoneyProvider::Telecel);

        let (number, provider) = normalise_ghana_mobile_money("233201234567").unwrap();
        assert_eq!(number, "+233201234567");
        assert_eq!(provider, MobileMoneyProvider::Telecel);

        let (number, provider) = normalise_ghana_mobile_money("0271234567").unwrap();
        assert_eq!(number, "+233271234567");
        assert_eq!(provider, MobileMoneyProvider::AirtelTigo);
    }

    #[test]
    fn invalid_ghana_mobile_money_numbers_are_rejected() {
        for bad in [
            "",
            "+23324123456",
            "+2332412345678",
            "+23324123456a",
            "+233991234567",
            "0241234567",
            "+234241234567",
        ] {
            assert!(
                normalise_ghana_mobile_money(bad).is_err(),
                "{bad:?} should be refused"
            );
        }
    }

    #[test]
    fn ghana_accounts_are_accepted_with_expected_currency() {
        assert_eq!(Country::parse("GH").unwrap().currency(), "GHS");
        assert_eq!(Country::parse("ng").unwrap().currency(), "NGN");
        assert!(Country::parse("KE").is_err());
        assert!(AccountType::parse("mobile_money").is_ok());
        assert!(AccountType::parse("crypto").is_err());
        assert!(MobileMoneyProvider::parse("mtn").is_ok());
        assert!(MobileMoneyProvider::parse("unknown").is_err());
    }
}
